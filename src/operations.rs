//! Source-aware safe removal & cleanup operations.
//! Enforces strict identifier rules, essential/core protection, APT dry-run verification,
//! optional orphan dependency / sandbox data cleanup, and non-shell process execution.
use crate::scanner::{apt_package_protections, protection_status, AppEntry, Source};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalMode {
    KeepConfig,
    Purge,
}

#[derive(Clone, Debug)]
pub struct RemovalOptions {
    pub mode: RemovalMode,
    pub apt_autoremove: bool,
    pub snap_purge: bool,
    pub flatpak_delete_data: bool,
    pub appimage_use_trash: bool,
    pub remove_desktop_launcher: bool,
    pub trash_sandbox_data: bool,
    pub custom_appimage_dirs: Vec<String>,
}

impl RemovalOptions {
    pub fn with_mode(mode: RemovalMode) -> Self {
        Self {
            mode,
            apt_autoremove: false,
            snap_purge: mode == RemovalMode::Purge,
            flatpak_delete_data: mode == RemovalMode::Purge,
            appimage_use_trash: true,
            remove_desktop_launcher: true,
            trash_sandbox_data: false,
            custom_appimage_dirs: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Command {
        program: &'static str,
        args: Vec<String>,
    },
    AppImage {
        path: PathBuf,
        use_trash: bool,
        allowed_custom_dirs: Vec<String>,
    },
    UserDesktopShortcut {
        path: PathBuf,
        use_trash: bool,
    },
}

#[derive(Clone, Debug)]
pub struct RemovalPlan {
    pub command: String,
    pub note: String,
    pub action: Action,
    pub cleanup_launcher: Option<PathBuf>,
    pub cleanup_sandbox_dirs: Vec<PathBuf>,
    pub requires_apt_preview: bool,
}

#[derive(Clone, Debug)]
pub struct AptSimulation {
    pub summary_text: String,
    pub affected_count: usize,
    pub blocked_critical: Vec<String>,
}

pub fn valid_id(id: &str, source: &Source) -> bool {
    if id.is_empty() || id.len() > 200 || id.starts_with('-') || id.contains("..") {
        return false;
    }
    match source {
        Source::Apt => {
            let mut parts = id.split(':');
            let name = parts.next().unwrap_or("");
            let arch = parts.next();
            parts.next().is_none()
                && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".+-".contains(c))
                && !name.ends_with('+')
                && !name.ends_with('-')
                && arch
                    .map(|a| {
                        !a.is_empty()
                            && a.chars()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    })
                    .unwrap_or(true)
        }
        Source::Snap => {
            let (name, instance) = id
                .split_once('_')
                .map_or((id, None), |(name, key)| (name, Some(key)));
            !name.is_empty()
                && !name.starts_with('-')
                && name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                && instance.is_none_or(|key| {
                    !key.is_empty()
                        && key.len() <= 10
                        && key
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                })
        }
        Source::Flatpak => {
            id.contains('.')
                && id.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                })
        }
        _ => false,
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn validate_appimage_path(path: &str, custom_dirs: &[String]) -> Result<PathBuf, String> {
    let target = Path::new(path);
    if !target.is_absolute() || !path.to_ascii_lowercase().ends_with(".appimage") {
        return Err("不是有效的 AppImage 绝对路径".into());
    }
    let metadata = std::fs::symlink_metadata(target).map_err(|e| format!("文件无法访问：{e}"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("目标不是普通文件或是符号链接，禁止删除".into());
    }
    let real = target.canonicalize().map_err(|e| e.to_string())?;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("无法识别主目录，不允许自动删除")?;
    let builtin_roots = [
        "Applications",
        "应用程序",
        ".local/bin",
        "bin",
        "Downloads",
        "下载",
    ];
    let in_builtin = builtin_roots.iter().any(|p| {
        home.join(p)
            .canonicalize()
            .is_ok_and(|root| real.starts_with(root))
    });
    let in_custom = custom_dirs.iter().any(|d| {
        Path::new(d)
            .canonicalize()
            .is_ok_and(|root| real.starts_with(root))
    });
    if !in_builtin && !in_custom {
        return Err("AppImage 不在受管理目录内（可在「设置」中添加自定义目录或手动处理）".into());
    }
    Ok(real)
}

fn validate_user_desktop_launcher(path: &str) -> Result<PathBuf, String> {
    if path.is_empty() {
        return Err("未提供桌面启动器路径".into());
    }
    let target = Path::new(path);
    if !target.is_absolute() || target.extension().and_then(|e| e.to_str()) != Some("desktop") {
        return Err("不是有效的 .desktop 启动器文件".into());
    }
    let meta = std::fs::symlink_metadata(target).map_err(|e| format!("启动器文件无法访问：{e}"))?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err("启动器不是普通文件或是符号链接，禁止自动移除".into());
    }
    let real = target.canonicalize().map_err(|e| e.to_string())?;
    let home = canonical_home().ok_or("无法确定用户主目录")?;
    let allowed_dir = home.join(".local/share/applications");
    if !real.starts_with(&allowed_dir) {
        return Err("该 .desktop 位于系统目录且未知包归属，禁止直接删除".into());
    }
    Ok(real)
}

fn canonical_home() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("HOME")?)
        .canonicalize()
        .ok()?;
    (path.is_absolute() && path != Path::new("/") && path.is_dir()).then_some(path)
}

const CLEANUP_ROOTS: &[&str] = &[".var/app", "snap", ".config", ".cache", ".local/share"];

fn approved_cleanup_path(home: &Path, target: &Path) -> Option<PathBuf> {
    if !target.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let real = target.canonicalize().ok()?;
    (target == real
        && CLEANUP_ROOTS.iter().any(|root| {
            let root = home.join(root);
            real != root && real.starts_with(root)
        }))
    .then_some(real)
}

fn validate_sandbox_dir(path: &str, app: &AppEntry) -> Option<PathBuf> {
    let home = canonical_home()?;
    let raw_home = PathBuf::from(std::env::var_os("HOME")?);
    let target = Path::new(path);
    if !target.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let relative = target
        .strip_prefix(raw_home)
        .or_else(|_| target.strip_prefix(&home))
        .ok()?;
    let candidate = home.join(relative);
    let expected = match app.source {
        Source::Flatpak if valid_id(&app.id, &app.source) => home.join(".var/app").join(&app.id),
        Source::Snap if valid_id(&app.id, &app.source) => home.join("snap").join(&app.id),
        _ => return None,
    };
    if candidate != expected {
        return None;
    }
    approved_cleanup_path(&home, &candidate)
}

fn list_bounded(root: &Path, depth: usize, limit: &mut usize, paths: &mut Vec<String>) {
    if depth == 0 || *limit == 0 {
        return;
    }
    let Ok(mut entries) = fs::read_dir(root) else {
        return;
    };
    while *limit != 0 {
        let Some(entry) = entries.next() else { break };
        *limit -= 1;
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        paths.push(path.display().to_string());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            list_bounded(&path, depth - 1, limit, paths);
        }
    }
}

/// List installed paths without elevation. Directory traversal never follows child symlinks.
pub fn inspect_app_files(app: &AppEntry) -> Result<Vec<String>, String> {
    if matches!(app.source, Source::Apt | Source::Snap | Source::Flatpak)
        && !valid_id(&app.id, &app.source)
    {
        return Err("包标识不安全，无法列出已安装文件".into());
    }
    if app.source == Source::Apt {
        let output = Command::new("dpkg-query")
            .args(["-L", "--", &app.id])
            .output()
            .map_err(|e| format!("无法调用 dpkg-query：{e}"))?;
        if !output.status.success() {
            return Err(format!(
                "dpkg-query 列出文件失败：{}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut paths: Vec<_> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect();
        paths.sort_unstable();
        paths.dedup();
        return Ok(paths);
    }

    let mut paths = vec![app.launcher.clone()];
    paths.extend(app.user_data.iter().map(|data| data.path.clone()));
    match app.source {
        Source::Snap => {
            let root = Path::new("/snap").join(&app.id).join("current");
            paths.push(root.display().to_string());
            list_bounded(&root, 3, &mut 1500, &mut paths);
            add_existing_home_path(&mut paths, Path::new("snap").join(&app.id));
        }
        Source::Flatpak => {
            let root = Path::new(&app.path);
            paths.push(app.path.clone());
            if root.is_absolute() {
                list_bounded(root, 3, &mut 1500, &mut paths);
            }
            add_existing_home_path(&mut paths, Path::new(".var/app").join(&app.id));
            let desktop = format!("flatpak/exports/share/applications/{}.desktop", app.id);
            let system = Path::new("/var/lib").join(&desktop);
            if app.scope != crate::scanner::InstallScope::User && system.is_file() {
                paths.push(system.display().to_string());
            }
            if app.scope != crate::scanner::InstallScope::System {
                add_existing_home_path(&mut paths, Path::new(".local/share").join(desktop));
            }
        }
        Source::AppImage => {
            if !app.path.is_empty() {
                paths.push(match fs::metadata(&app.path) {
                    Ok(meta) if meta.is_file() => format!("{} ({} bytes)", app.path, meta.len()),
                    _ => app.path.clone(),
                });
            }
        }
        Source::Manual => {
            paths.push(app.path.clone());
            let root = Path::new(&app.path);
            if root.is_absolute() && root.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                list_bounded(root, 2, &mut 1000, &mut paths);
            }
        }
        Source::Apt => unreachable!(),
    }
    paths.retain(|path| !path.is_empty());
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

fn add_existing_home_path(paths: &mut Vec<String>, relative: PathBuf) {
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home).join(relative);
        if path.exists() {
            paths.push(path.display().to_string());
        }
    }
}

pub fn removal_plan(app: &AppEntry, mode: RemovalMode) -> Result<RemovalPlan, String> {
    removal_plan_with_options(app, &RemovalOptions::with_mode(mode))
}

pub fn removal_plan_with_options(
    app: &AppEntry,
    opts: &RemovalOptions,
) -> Result<RemovalPlan, String> {
    if app.is_protected || protection_status(&app.id, false).0 {
        let reason = app
            .protection_reason
            .as_deref()
            .unwrap_or("操作系统或桌面关键保护包");
        return Err(format!("已启用安全锁：{reason}，禁止通过图形界面卸载。"));
    }

    let cleanup_sandbox_dirs: Vec<PathBuf> = if opts.trash_sandbox_data {
        app.user_data
            .iter()
            .filter(|d| d.safe_to_trash)
            .filter_map(|d| validate_sandbox_dir(&d.path, app))
            .collect()
    } else {
        Vec::new()
    };

    match app.source {
        Source::Apt | Source::Snap | Source::Flatpak => {
            if !valid_id(&app.id, &app.source) {
                return Err("包标识不安全或无法确认，禁止自动卸载".into());
            }
        }
        Source::Manual => {
            let shortcut = validate_user_desktop_launcher(&app.launcher).map_err(|_| {
                "手动安装的软件归属无法验证，禁止自动删除；仅可清理有效的个人 .desktop 快捷方式"
                    .to_string()
            })?;
            let cmd = if opts.appimage_use_trash {
                format!("gio trash -- {}", quote(&shortcut.to_string_lossy()))
            } else {
                format!("rm -- {}", quote(&shortcut.to_string_lossy()))
            };
            return Ok(RemovalPlan {
                command: cmd,
                note: "仅清理 ~/.local/share/applications 下的个人快捷方式入口，不会删除未知程序目录或用户文档。".into(),
                action: Action::UserDesktopShortcut {
                    path: shortcut,
                    use_trash: opts.appimage_use_trash,
                },
                cleanup_launcher: None,
                cleanup_sandbox_dirs: Vec::new(),
                requires_apt_preview: false,
            });
        }
        Source::AppImage => {
            let path = validate_appimage_path(&app.path, &opts.custom_appimage_dirs)?;
            let cleanup_launcher = if opts.remove_desktop_launcher && !app.launcher.is_empty() {
                validate_user_desktop_launcher(&app.launcher).ok()
            } else {
                None
            };
            let op_cmd = if opts.appimage_use_trash {
                "gio trash --"
            } else {
                "rm --"
            };
            let mut cmd = format!("{op_cmd} {}", quote(&path.to_string_lossy()));
            if let Some(ref desk) = cleanup_launcher {
                cmd.push_str(&format!("\n{op_cmd} {}", quote(&desk.to_string_lossy())));
            }
            let note = if opts.appimage_use_trash {
                "默认将 AppImage 本体（及勾选的关联快捷方式）安全移入系统回收站，可随时从回收站恢复。"
            } else {
                "将直接永久删除该 AppImage 文件（不经过回收站），不会误删 ~/.config 中的个人数据。"
            };
            return Ok(RemovalPlan {
                command: cmd,
                note: note.into(),
                action: Action::AppImage {
                    path,
                    use_trash: opts.appimage_use_trash,
                    allowed_custom_dirs: opts.custom_appimage_dirs.clone(),
                },
                cleanup_launcher,
                cleanup_sandbox_dirs,
                requires_apt_preview: false,
            });
        }
    }

    match app.source {
        Source::Apt => {
            let apt_args = apt_operation_args(app, opts);
            let command = format!(
                "sudo apt-get {} -- {}",
                apt_args[..apt_args.len() - 2].join(" "),
                quote(&app.id)
            );
            let mut args = vec!["/usr/bin/apt-get".into(), "-y".into()];
            args.extend(apt_args.into_iter().map(str::to_owned));

            Ok(RemovalPlan {
                command,
                note: "确认后将再次运行 APT 模拟比对依赖，若涉及系统核心包将自动拦截，通过后经 Polkit 提权执行。".into(),
                action: Action::Command {
                    program: "/usr/bin/pkexec",
                    args,
                },
                cleanup_launcher: None,
                cleanup_sandbox_dirs,
                requires_apt_preview: true,
            })
        }
        Source::Snap => {
            let mut args = vec!["/usr/bin/snap".to_string(), "remove".to_string()];
            let mut cmd = String::from("sudo snap remove");
            if opts.snap_purge {
                args.push("--purge".to_string());
                cmd.push_str(" --purge");
            }
            args.push(app.id.clone());
            cmd.push_str(&format!(" {}", quote(&app.id)));
            let note = if opts.snap_purge {
                "已启用 --purge：卸载 Snap 应用并直接清除快照数据，释放全部快照空间。"
            } else {
                "标准卸载：Snap 默认保留一份快照以便日后恢复，勾选「不保留快照彻底清理」可释放空间。"
            };
            Ok(RemovalPlan {
                command: cmd,
                note: note.into(),
                action: Action::Command {
                    program: "/usr/bin/pkexec",
                    args,
                },
                cleanup_launcher: None,
                cleanup_sandbox_dirs,
                requires_apt_preview: false,
            })
        }
        Source::Flatpak => {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("无法确定主目录")?;
            let user = Path::new(&app.path).starts_with(home.join(".local/share/flatpak/app"));
            let system = Path::new(&app.path).starts_with("/var/lib/flatpak/app");
            if !user && !system {
                return Err("Flatpak 安装范围不明确，禁止自动卸载".into());
            }
            let scope = if user { "--user" } else { "--system" };
            let mut args = vec![
                "uninstall".to_string(),
                scope.to_string(),
                "--noninteractive".to_string(),
            ];
            let mut flags_str = scope.to_string();
            if opts.flatpak_delete_data {
                args.push("--delete-data".to_string());
                flags_str.push_str(" --delete-data");
            }
            args.push(app.id.clone());
            let (program, command) = if user {
                (
                    "/usr/bin/flatpak",
                    format!("flatpak uninstall {flags_str} {}", quote(&app.id)),
                )
            } else {
                args.insert(0, "/usr/bin/flatpak".into());
                (
                    "/usr/bin/pkexec",
                    format!("sudo flatpak uninstall {flags_str} {}", quote(&app.id)),
                )
            };
            let note = if opts.flatpak_delete_data {
                "卸载指定 Flatpak 应用并同步清除 ~/.var/app 下的专属沙盒数据（保留共享 Runtime）。"
            } else {
                "仅卸载指定 Flatpak 应用本体，保留共享 Runtime 与 ~/.var/app 中的个人配置。"
            };
            Ok(RemovalPlan {
                command,
                note: note.into(),
                action: Action::Command { program, args },
                cleanup_launcher: None,
                cleanup_sandbox_dirs,
                requires_apt_preview: false,
            })
        }
        _ => unreachable!(),
    }
}

fn apt_operation_args<'a>(app: &'a AppEntry, opts: &RemovalOptions) -> Vec<&'a str> {
    let mut args = vec![if opts.mode == RemovalMode::Purge {
        "purge"
    } else {
        "remove"
    }];
    if opts.apt_autoremove {
        args.push("--auto-remove");
    }
    args.extend(["--", &app.id]);
    args
}

pub fn apt_simulate(app: &AppEntry, opts: &RemovalOptions) -> Result<AptSimulation, String> {
    if app.source != Source::Apt || !valid_id(&app.id, &app.source) {
        return Err("不是可模拟的 APT 软件包".into());
    }
    let output = Command::new("/usr/bin/apt-get")
        .env("LC_ALL", "C")
        .arg("-s")
        .args(apt_operation_args(app, opts))
        .output()
        .map_err(|e| format!("APT 模拟检查未启动：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "APT 模拟失败：{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    parse_apt_simulation(
        &String::from_utf8_lossy(&output.stdout),
        &apt_package_protections(),
    )
}

fn parse_apt_simulation(text: &str, protected: &HashSet<String>) -> Result<AptSimulation, String> {
    let mut affected = Vec::new();
    let mut blocked_critical = Vec::new();

    for line in text.lines() {
        if line.starts_with("Remv ") || line.starts_with("Purg ") || line.starts_with("Inst ") {
            affected.push(line.to_string());
            if line.starts_with("Remv ") || line.starts_with("Purg ") {
                if let Some(pkg_token) = line.split_whitespace().nth(1) {
                    if (protected.contains(pkg_token) || protection_status(pkg_token, false).0)
                        && !blocked_critical.iter().any(|pkg| pkg == pkg_token)
                    {
                        blocked_critical.push(pkg_token.to_string());
                    }
                }
            }
        }
    }

    if affected.is_empty() {
        return Err("没有检测到可移除的软件包，已阻止执行".into());
    }

    let mut summary = String::new();
    if !blocked_critical.is_empty() {
        summary.push_str(&format!(
            "⛔ 安全拦截：卸载此包将连带移除关键系统/桌面组件 [{}]，已自动锁定执行按钮！\n\n",
            blocked_critical.join(", ")
        ));
    } else if affected.len() > 15 {
        summary.push_str(&format!(
            "⚠️ 注意：本次操作将连带影响 {} 个软件包，请仔细核对下方列表后再确认！\n\n",
            affected.len()
        ));
    }
    summary.push_str(&format!(
        "预计受影响的软件包（共 {} 项）：\n{}",
        affected.len(),
        affected.join("\n")
    ));

    Ok(AptSimulation {
        summary_text: summary,
        affected_count: affected.len(),
        blocked_critical,
    })
}

pub fn apt_preview(app: &AppEntry, mode: RemovalMode) -> Result<String, String> {
    let sim = apt_simulate(app, &RemovalOptions::with_mode(mode))?;
    if !sim.blocked_critical.is_empty() {
        return Err(sim.summary_text);
    }
    Ok(sim.summary_text)
}

fn trash_or_delete_path(path: &Path, use_trash: bool) -> Result<String, String> {
    if use_trash {
        let out = Command::new("gio")
            .args(["trash", "--"])
            .arg(path)
            .output()
            .map_err(|e| format!("无法调用 gio trash（可取消勾选移入回收站改为直接删除）：{e}"))?;
        if out.status.success() {
            Ok(format!("已移入回收站：{}", path.display()))
        } else {
            Err(format!(
                "移入回收站失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    } else {
        std::fs::remove_file(path).map_err(|e| format!("删除文件失败：{e}"))?;
        Ok(format!("已永久删除：{}", path.display()))
    }
}

/// Recheck APT's preview and bind the executed action to the confirmed options.
pub fn execute_verified(
    app: &AppEntry,
    opts: &RemovalOptions,
    plan: &RemovalPlan,
    expected_apt_summary: Option<&str>,
) -> Result<String, String> {
    execute_verified_with(app, opts, plan, expected_apt_summary, apt_simulate, execute)
}

fn execute_verified_with(
    app: &AppEntry,
    opts: &RemovalOptions,
    plan: &RemovalPlan,
    expected_apt_summary: Option<&str>,
    simulate: impl FnOnce(&AppEntry, &RemovalOptions) -> Result<AptSimulation, String>,
    run: impl FnOnce(&RemovalPlan) -> Result<String, String>,
) -> Result<String, String> {
    if plan.requires_apt_preview || app.source == Source::Apt {
        let confirmed = removal_plan_with_options(app, opts)?;
        if !plan.requires_apt_preview
            || !confirmed.requires_apt_preview
            || confirmed.action != plan.action
            || confirmed.cleanup_launcher != plan.cleanup_launcher
            || confirmed.cleanup_sandbox_dirs != plan.cleanup_sandbox_dirs
        {
            return Err("APT 执行计划与确认的卸载选项不一致".into());
        }
        let sim = simulate(app, opts)?;
        if !sim.blocked_critical.is_empty() {
            return Err(sim.summary_text);
        }
        if expected_apt_summary != Some(sim.summary_text.as_str()) {
            return Err("APT 模拟结果发生变化，请重新确认卸载计划".into());
        }
    }
    run(plan)
}

pub fn execute(plan: &RemovalPlan) -> Result<String, String> {
    let mut logs = Vec::new();
    match &plan.action {
        Action::AppImage {
            path,
            use_trash,
            allowed_custom_dirs,
        } => {
            let checked = validate_appimage_path(&path.to_string_lossy(), allowed_custom_dirs)?;
            if checked != *path {
                return Err("文件在确认后发生变化，已取消操作".into());
            }
            logs.push(trash_or_delete_path(path, *use_trash)?);
            if let Some(ref launcher) = plan.cleanup_launcher {
                if let Ok(valid_desk) = validate_user_desktop_launcher(&launcher.to_string_lossy())
                {
                    if valid_desk == *launcher {
                        if let Ok(msg) = trash_or_delete_path(launcher, *use_trash) {
                            logs.push(format!("关联快捷方式：{msg}"));
                        }
                    }
                }
            }
        }
        Action::UserDesktopShortcut { path, use_trash } => {
            let checked = validate_user_desktop_launcher(&path.to_string_lossy())?;
            if checked != *path {
                return Err("快捷方式路径在确认后发生变化，已取消操作".into());
            }
            logs.push(trash_or_delete_path(path, *use_trash)?);
        }
        Action::Command { program, args } => {
            let out = Command::new(program)
                .args(args)
                .output()
                .map_err(|e| format!("命令启动失败：{e}"))?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !out.status.success() {
                return Err(format!("退出状态：{}\n{}\n{}", out.status, stdout, stderr)
                    .chars()
                    .take(8000)
                    .collect());
            }
            logs.push(format!(
                "操作完成\n{}",
                stdout.chars().take(7500).collect::<String>()
            ));
        }
    }

    if !plan.cleanup_sandbox_dirs.is_empty() {
        if let Some(home) = canonical_home() {
            for path in &plan.cleanup_sandbox_dirs {
                if let Some(sandbox) = approved_cleanup_path(&home, path) {
                    match trash_or_delete_path(&sandbox, true) {
                        Ok(message) => logs.push(format!("沙盒数据：{message}")),
                        Err(error) => logs.push(format!(
                            "沙盒数据清理失败（{}）：{error}",
                            sandbox.display()
                        )),
                    }
                }
            }
        }
    }

    Ok(logs.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(source: Source, id: &str, path: &str) -> AppEntry {
        AppEntry::minimal(source, id, path)
    }

    #[test]
    fn apt_remove_purge_and_autoremove_plans() {
        let plan = removal_plan(
            &entry(Source::Apt, "gimp:amd64", ""),
            RemovalMode::KeepConfig,
        )
        .unwrap();
        assert_eq!(plan.command, "sudo apt-get remove -- 'gimp:amd64'");
        assert!(plan.requires_apt_preview);

        let mut opts = RemovalOptions::with_mode(RemovalMode::Purge);
        opts.apt_autoremove = true;
        let purge = removal_plan_with_options(&entry(Source::Apt, "gimp", ""), &opts).unwrap();
        assert_eq!(purge.command, "sudo apt-get purge --auto-remove -- 'gimp'");
    }

    #[test]
    fn block_protected_system_packages() {
        let mut core = entry(Source::Apt, "gnome-shell", "/usr/bin/gnome-shell");
        core.is_protected = true;
        assert!(removal_plan(&core, RemovalMode::KeepConfig).is_err());
        assert!(removal_plan(
            &entry(Source::Apt, "ubuntu-desktop", ""),
            RemovalMode::KeepConfig
        )
        .is_err());
    }

    #[test]
    fn reject_untrusted_ids_and_unknown_ownership() {
        for id in ["-y", "*", "a b", "app-", "app+", "foo/../../etc", "x\n-y"] {
            assert!(
                removal_plan(&entry(Source::Apt, id, ""), RemovalMode::KeepConfig).is_err(),
                "{id}"
            );
        }
        assert!(removal_plan(
            &entry(Source::Manual, "misc", "/usr/bin/misc"),
            RemovalMode::KeepConfig
        )
        .is_err());
    }

    #[test]
    fn scoped_flatpak_and_snap_options() {
        let user = std::env::var("HOME").unwrap_or_else(|_| "/home/test".into());
        let mut opts = RemovalOptions::with_mode(RemovalMode::Purge);
        opts.flatpak_delete_data = true;
        let plan = removal_plan_with_options(
            &entry(
                Source::Flatpak,
                "org.gimp.GIMP",
                &format!("{user}/.local/share/flatpak/app/org.gimp.GIMP"),
            ),
            &opts,
        )
        .unwrap();
        assert!(plan.command.contains("--user --delete-data"));
        assert!(matches!(
            plan.action,
            Action::Command {
                program: "/usr/bin/flatpak",
                ..
            }
        ));

        opts.snap_purge = true;
        let snap_plan =
            removal_plan_with_options(&entry(Source::Snap, "firefox", ""), &opts).unwrap();
        assert!(snap_plan.command.contains("snap remove --purge 'firefox'"));
    }

    #[test]
    fn protect_appimage_paths() {
        assert!(removal_plan(
            &entry(Source::AppImage, "app", "/etc/hosts"),
            RemovalMode::KeepConfig
        )
        .is_err());
        assert!(removal_plan(
            &entry(Source::Flatpak, "org.example.App", "/random/location"),
            RemovalMode::KeepConfig
        )
        .is_err());
    }

    #[test]
    fn inspect_paths_from_all_sources() {
        use crate::scanner::{InstallScope, UserDataPath};
        let fixture = crate::scanner::tests::Fixture::new();
        let root = fixture.path().join("installed");
        let middle = root.join("one/two");
        let deep = middle.join("three");
        fs::create_dir_all(&deep).unwrap();
        let payload = deep.join("payload");
        let link = root.join("outside");
        fs::write(&payload, b"payload").unwrap();
        std::os::unix::fs::symlink(fixture.path(), &link).unwrap();

        let mut manual = entry(Source::Manual, "program", root.to_str().unwrap());
        manual.launcher = "/saved/launcher.desktop".into();
        manual.user_data.push(UserDataPath {
            label: "data".into(),
            path: "/saved/data".into(),
            size_kib: None,
            safe_to_trash: false,
        });
        let paths = inspect_app_files(&manual).unwrap();
        assert!(paths.contains(&manual.path) && paths.contains(&manual.launcher));
        assert!(paths.contains(&manual.user_data[0].path));
        assert!(paths.contains(&middle.display().to_string()));
        assert!(paths.contains(&link.display().to_string()));
        assert!(!paths.contains(&deep.display().to_string()));
        assert!(!paths.iter().any(|path| path.contains("outside/")));

        let mut flatpak = manual.clone();
        flatpak.id = "org.example.App".into();
        flatpak.source = Source::Flatpak;
        flatpak.scope = InstallScope::User;
        let paths = inspect_app_files(&flatpak).unwrap();
        assert!(paths.contains(&deep.display().to_string()));
        assert!(!paths.contains(&payload.display().to_string()));
        assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));

        let image = fixture.path().join("test.AppImage");
        fs::write(&image, b"123").unwrap();
        let mut appimage = manual.clone();
        appimage.source = Source::AppImage;
        appimage.path = image.display().to_string();
        let result = inspect_app_files(&appimage).unwrap();
        assert!(result.contains(&format!("{} (3 bytes)", image.display())));
        assert!(result.contains(&manual.launcher) && result.contains(&manual.user_data[0].path));

        let mut snap = manual.clone();
        snap.source = Source::Snap;
        snap.id = "example-snap".into();
        let result = inspect_app_files(&snap).unwrap();
        assert!(result.contains(&"/snap/example-snap/current".into()));
        assert!(result.contains(&manual.launcher));

        for source in [Source::Apt, Source::Snap, Source::Flatpak] {
            assert!(inspect_app_files(&entry(source, "../invalid", "")).is_err());
        }
        // A host with dpkg can exercise the real read-only package query.
        if Command::new("dpkg-query")
            .args(["-W", "dpkg"])
            .output()
            .is_ok_and(|out| out.status.success())
        {
            let paths = inspect_app_files(&entry(Source::Apt, "dpkg", "")).unwrap();
            assert!(paths.iter().any(|path| path.ends_with("/bin/dpkg")));
            assert!(paths.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }

    #[test]
    fn listing_does_not_exceed_its_shared_entry_budget() {
        let fixture = crate::scanner::tests::Fixture::new();
        let child = fixture.path().join("sub");
        fs::create_dir(&child).unwrap();
        for index in 0..10 {
            fs::write(child.join(index.to_string()), b"").unwrap();
        }
        let mut paths = Vec::new();
        list_bounded(fixture.path(), 3, &mut 5, &mut paths);
        assert_eq!(paths.len(), 5);
    }

    #[test]
    fn apt_simulation_tracks_affected_packages_and_protected_removals() {
        let sim = parse_apt_simulation(
            "Reading package lists...\nRemv apt [1]\nPurg other:amd64 [2]\nPurg other:amd64 [2]\nInst incoming (1)\nConf incoming (1)\n",
            &HashSet::from(["other:amd64".into()]),
        ).unwrap();
        assert_eq!(sim.affected_count, 4);
        assert_eq!(sim.blocked_critical, ["apt", "other:amd64"]);
        assert!(sim.summary_text.contains("Inst incoming (1)"));
        assert!(!sim.summary_text.contains("Conf incoming"));
        assert!(parse_apt_simulation("Conf only (1)", &HashSet::new()).is_err());
        assert!(apt_simulate(
            &entry(Source::Apt, "-y", ""),
            &RemovalOptions::with_mode(RemovalMode::KeepConfig)
        )
        .is_err());
    }

    #[test]
    fn verified_removal_requires_matching_options_and_safe_unchanged_preview() {
        let app = entry(Source::Apt, "example-package", "");
        let mut opts = RemovalOptions::with_mode(RemovalMode::Purge);
        opts.apt_autoremove = true;
        let plan = removal_plan_with_options(&app, &opts).unwrap();
        let safe = parse_apt_simulation("Purg example-package [1]", &HashSet::new()).unwrap();
        let simulate = |actual_app: &AppEntry, actual_opts: &RemovalOptions| {
            assert_eq!(actual_app.id, app.id);
            assert!(std::ptr::eq(actual_opts, &opts));
            assert_eq!(
                apt_operation_args(actual_app, actual_opts),
                ["purge", "--auto-remove", "--", "example-package"]
            );
            Ok(safe.clone())
        };
        assert_eq!(
            execute_verified_with(
                &app,
                &opts,
                &plan,
                Some(&safe.summary_text),
                simulate,
                |confirmed| {
                    assert_eq!(confirmed.action, plan.action);
                    Ok("executed".into())
                }
            )
            .unwrap(),
            "executed"
        );
        for expected in [None, Some("stale")] {
            assert!(
                execute_verified_with(&app, &opts, &plan, expected, simulate, |_| panic!(
                    "stale preview executed"
                ))
                .is_err()
            );
        }
        let blocked = parse_apt_simulation("Purg systemd [1]", &HashSet::new()).unwrap();
        assert!(execute_verified_with(
            &app,
            &opts,
            &plan,
            Some(&blocked.summary_text),
            |_, _| Ok(blocked.clone()),
            |_| panic!("protected removal executed")
        )
        .is_err());
        let different = RemovalOptions::with_mode(RemovalMode::KeepConfig);
        assert!(execute_verified(&app, &different, &plan, Some(&safe.summary_text)).is_err());
        let mut bypass = plan.clone();
        bypass.requires_apt_preview = false;
        assert!(execute_verified(&app, &opts, &bypass, Some(&safe.summary_text)).is_err());
    }

    #[test]
    fn cleanup_paths_exclude_roots_and_symlink_escapes() {
        let fixture = crate::scanner::tests::Fixture::new();
        let root = fixture.path().join("home");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(outside.join("payload")).unwrap();
        for allowed in CLEANUP_ROOTS {
            let base = root.join(allowed);
            let child = base.join("example");
            fs::create_dir_all(&child).unwrap();
            assert_eq!(approved_cleanup_path(&root, &child), Some(child));
            assert!(approved_cleanup_path(&root, &base).is_none());
        }
        std::os::unix::fs::symlink(&outside, root.join(".config/escape")).unwrap();
        assert!(approved_cleanup_path(&root, &root).is_none());
        assert!(approved_cleanup_path(&root, &root.join(".config/escape")).is_none());
        assert!(approved_cleanup_path(&root, &root.join(".config/escape/payload")).is_none());
        fs::remove_dir_all(root.join(".cache")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(".cache")).unwrap();
        assert!(approved_cleanup_path(&root, &root.join(".cache/payload")).is_none());
    }

    #[test]
    fn shortcut_appimage_and_sandbox_plan_options() {
        const CHILD: &str = "PAKSCOPE_TEST_HOME_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let fixture = crate::scanner::tests::Fixture::new();
            use std::os::unix::fs::PermissionsExt;
            let bin = fixture.path().join("bin");
            fs::create_dir(&bin).unwrap();
            let gio = bin.join("gio");
            fs::write(&gio, b"#!/bin/sh\n[ \"$1\" = trash ] && [ \"$2\" = -- ] || exit 1\nprintf '%s\\n' \"$3\" >> \"$HOME/trash-requests\"\n").unwrap();
            fs::set_permissions(&gio, fs::Permissions::from_mode(0o755)).unwrap();
            let command = std::env::current_exe().unwrap();
            let result = Command::new(command)
                .args([
                    "--exact",
                    "operations::tests::shortcut_appimage_and_sandbox_plan_options",
                ])
                .env(CHILD, "1")
                .env("PATH", &bin)
                .env("HOME", fixture.path())
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }
        let home = canonical_home().unwrap();
        let directory = home.join(".local/share/applications");
        fs::create_dir_all(&directory).unwrap();
        let launcher = directory.join("example.desktop");
        fs::write(
            &launcher,
            b"[Desktop Entry]\nType=Application\nName=Example\nExec=example\n",
        )
        .unwrap();
        let mut opts = RemovalOptions::with_mode(RemovalMode::KeepConfig);
        opts.appimage_use_trash = false;
        let mut app = entry(Source::Manual, "example", "/opt/example");
        app.launcher = launcher.display().to_string();
        let plan = removal_plan_with_options(&app, &opts).unwrap();
        assert_eq!(
            plan.action,
            Action::UserDesktopShortcut {
                path: launcher.clone(),
                use_trash: false
            }
        );
        assert!(
            removal_plan_with_options(&entry(Source::Manual, "example", &app.path), &opts)
                .unwrap_err()
                .contains("禁止自动删除")
        );

        let custom = home.join("custom");
        fs::create_dir(&custom).unwrap();
        let image = custom.join("example.AppImage");
        fs::write(&image, b"test").unwrap();
        app.source = Source::AppImage;
        app.path = image.display().to_string();
        assert!(removal_plan_with_options(&app, &opts).is_err());
        opts.custom_appimage_dirs.push(custom.display().to_string());
        assert_eq!(
            removal_plan_with_options(&app, &opts)
                .unwrap()
                .cleanup_launcher,
            Some(launcher)
        );
        opts.remove_desktop_launcher = false;
        opts.appimage_use_trash = true;
        let plan = removal_plan_with_options(&app, &opts).unwrap();
        assert!(plan.cleanup_launcher.is_none());
        assert!(matches!(
            plan.action,
            Action::AppImage {
                use_trash: true,
                ..
            }
        ));

        let sandbox = home.join("snap/example");
        fs::create_dir_all(&sandbox).unwrap();
        let mut snap = entry(Source::Snap, "example", "");
        snap.user_data.push(crate::scanner::UserDataPath {
            label: "sandbox".into(),
            path: sandbox.display().to_string(),
            size_kib: None,
            safe_to_trash: true,
        });
        assert!(removal_plan_with_options(&snap, &opts)
            .unwrap()
            .cleanup_sandbox_dirs
            .is_empty());
        opts.trash_sandbox_data = true;
        assert_eq!(
            removal_plan_with_options(&snap, &opts)
                .unwrap()
                .cleanup_sandbox_dirs,
            [sandbox]
        );

        let allowed = home.join(".config/example");
        fs::create_dir_all(&allowed).unwrap();
        let plan = RemovalPlan {
            command: String::new(),
            note: String::new(),
            action: Action::Command {
                program: "/bin/true",
                args: Vec::new(),
            },
            cleanup_launcher: None,
            cleanup_sandbox_dirs: vec![home.clone(), home.join(".config"), allowed.clone()],
            requires_apt_preview: false,
        };
        let log = execute(&plan).unwrap();
        assert!(log.contains("已移入回收站"));
        assert_eq!(
            fs::read_to_string(home.join("trash-requests"))
                .unwrap()
                .trim(),
            allowed.to_str().unwrap()
        );
    }
}
