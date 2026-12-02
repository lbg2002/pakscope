//! Multi-source unprivileged Linux application & package inventory.
use crate::settings::{default_true, Settings};
use std::os::unix::fs::PermissionsExt;

mod inventory;
pub use inventory::{
    cache_path, clear_scan_cache, scan_directory_targeted, scan_full_and_cache, scan_incremental,
    scan_source_targeted, ScanMode, ScanReport, CACHE_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Apt,
    Snap,
    Flatpak,
    AppImage,
    Manual,
}

impl Source {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Apt => "APT / DEB",
            Self::Snap => "Snap",
            Self::Flatpak => "Flatpak",
            Self::AppImage => "AppImage",
            Self::Manual => "手动 / 本地",
        }
    }

    pub fn as_key(&self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Snap => "snap",
            Self::Flatpak => "flatpak",
            Self::AppImage => "appimage",
            Self::Manual => "manual",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallScope {
    System,
    User,
    #[default]
    Unknown,
}

impl InstallScope {
    pub fn label(&self) -> &'static str {
        match self {
            Self::System => "系统级",
            Self::User => "用户级",
            Self::Unknown => "未确定",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDataPath {
    pub label: String,
    pub path: String,
    pub size_kib: Option<u64>,
    pub safe_to_trash: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppEntry {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub summary: String,
    pub version: String,
    pub source: Source,
    pub scope: InstallScope,
    pub path: String,
    pub launcher: String,
    pub icon: String,
    pub command: String,
    pub categories: Vec<String>,
    pub size_kib: Option<u64>,
    pub size_note: String,
    pub confidence: String,
    pub is_protected: bool,
    pub protection_reason: Option<String>,
    pub is_cli: bool,
    pub broken_launcher: bool,
    pub duplicate_sources: Vec<String>,
    pub user_data: Vec<UserDataPath>,
}

impl AppEntry {
    pub fn minimal(source: Source, id: &str, path: &str) -> Self {
        Self {
            id: id.into(),
            name: id.into(),
            generic_name: String::new(),
            summary: String::new(),
            version: "1.0".into(),
            source,
            scope: InstallScope::System,
            path: path.into(),
            launcher: String::new(),
            icon: String::new(),
            command: String::new(),
            categories: Vec::new(),
            size_kib: None,
            size_note: String::new(),
            confidence: String::new(),
            is_protected: false,
            protection_reason: None,
            is_cli: false,
            broken_launcher: false,
            duplicate_sources: Vec::new(),
            user_data: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanOptions {
    pub include_cli: bool,
    pub scan_downloads_appimage: bool,
    pub custom_appimage_dirs: Vec<String>,
    #[serde(default = "default_true")]
    pub use_cache: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            include_cli: false,
            scan_downloads_appimage: false,
            custom_appimage_dirs: Vec::new(),
            use_cache: true,
        }
    }
}

impl ScanOptions {
    pub fn from_settings(s: &Settings) -> Self {
        Self {
            include_cli: s.include_cli_packages,
            use_cache: s.incremental_cache,
            scan_downloads_appimage: s.scan_downloads_appimage,
            custom_appimage_dirs: s.custom_appimage_dirs.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct DesktopMeta {
    name: String,
    chinese_name: String,
    generic_name: String,
    chinese_generic: String,
    comment: String,
    chinese_comment: String,
    icon: String,
    exec: String,
    try_exec: String,
    categories: Vec<String>,
    flatpak_id: String,
    snap_name: String,
    appimage_version: String,
    hidden: bool,
    no_display: bool,
    is_application: bool,
}

fn desktop_parse(content: &str) -> Option<DesktopMeta> {
    let mut meta = DesktopMeta::default();
    let mut section = "";
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line;
            continue;
        }
        if section != "[Desktop Entry]" || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        match key {
            "Name" => meta.name = val.to_string(),
            "Name[zh_CN]" | "Name[zh_SG]" | "Name[zh]" if !val.is_empty() => {
                if meta.chinese_name.is_empty() || key == "Name[zh_CN]" {
                    meta.chinese_name = val.to_string();
                }
            }
            "GenericName" => meta.generic_name = val.to_string(),
            "GenericName[zh_CN]" | "GenericName[zh]" if !val.is_empty() => {
                meta.chinese_generic = val.to_string();
            }
            "Comment" => meta.comment = val.to_string(),
            "Comment[zh_CN]" | "Comment[zh]" if !val.is_empty() => {
                meta.chinese_comment = val.to_string();
            }
            "Icon" => meta.icon = val.to_string(),
            "Exec" => meta.exec = val.to_string(),
            "TryExec" => meta.try_exec = val.to_string(),
            "Categories" => {
                meta.categories = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect();
            }
            "X-Flatpak" => meta.flatpak_id = val.to_string(),
            "X-SnapInstanceName" => meta.snap_name = val.to_string(),
            "X-AppImage-Version" => meta.appimage_version = val.to_string(),
            "Hidden" => meta.hidden = val.eq_ignore_ascii_case("true"),
            "NoDisplay" => meta.no_display = val.eq_ignore_ascii_case("true"),
            "Type" => meta.is_application = val == "Application",
            _ => {}
        }
    }
    if meta.hidden || meta.no_display || !meta.is_application {
        return None;
    }
    if !meta.chinese_name.is_empty() {
        meta.name = meta.chinese_name.clone();
    }
    if !meta.chinese_generic.is_empty() {
        meta.generic_name = meta.chinese_generic.clone();
    }
    if !meta.chinese_comment.is_empty() {
        meta.comment = meta.chinese_comment.clone();
    }
    if meta.name.is_empty() {
        return None;
    }
    Some(meta)
}

/// Tokenize a Desktop Entry `Exec=` line without invoking any shell.
pub fn tokenize_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if !in_single => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            }
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

/// Extract the primary executable token from `Exec=`, skipping `env` and `KEY=VALUE` assignments.
fn extract_command_token(exec: &str) -> Option<String> {
    let tokens = tokenize_exec(exec);
    let mut idx = 0;
    while idx < tokens.len() {
        let t = &tokens[idx];
        let base = Path::new(t)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(t);
        if base == "env" {
            idx += 1;
            continue;
        }
        if idx > 0 && !t.starts_with('/') && t.contains('=') && !t.starts_with('-') {
            idx += 1;
            continue;
        }
        if t.starts_with('-') && idx > 0 {
            idx += 1;
            continue;
        }
        if t.starts_with('%') {
            return None;
        }
        return Some(t.clone());
    }
    None
}

/// Resolve an `Exec=` or `TryExec=` command to an existing file on disk if determinable.
fn executable_from_desktop(exec: &str, try_exec: &str) -> (String, bool) {
    let candidate_str = if !try_exec.trim().is_empty() {
        Some(try_exec.trim().to_string())
    } else {
        extract_command_token(exec)
    };
    let Some(cmd) = candidate_str else {
        return (String::new(), false);
    };
    let base = Path::new(&cmd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&cmd);
    if matches!(
        base,
        "sh" | "bash" | "dash" | "python" | "python3" | "gio" | "xdg-open"
    ) {
        return (String::new(), false);
    }
    let p = Path::new(&cmd);
    if p.is_absolute() {
        if p.is_file() {
            return (p.display().to_string(), false);
        }
        return (String::new(), true);
    }
    if cmd.contains('/') {
        return (String::new(), false);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let file = dir.join(&cmd);
            if file.is_file() {
                return (file.display().to_string(), false);
            }
        }
    }
    (String::new(), false)
}

fn detect_flatpak_from_exec(meta: &DesktopMeta) -> Option<String> {
    if !meta.flatpak_id.is_empty() {
        return Some(meta.flatpak_id.clone());
    }
    let tokens = tokenize_exec(&meta.exec);
    let pos = tokens.iter().position(|t| {
        Path::new(t)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|b| b == "flatpak")
    })?;
    if tokens.get(pos + 1).map(String::as_str) != Some("run") {
        return None;
    }
    tokens[pos + 2..]
        .iter()
        .find(|t| !t.starts_with('-') && !t.starts_with('%') && t.contains('.'))
        .cloned()
}

fn detect_snap_from_exec(meta: &DesktopMeta) -> Option<String> {
    if !meta.snap_name.is_empty() {
        return Some(meta.snap_name.clone());
    }
    let tokens = tokenize_exec(&meta.exec);
    for (i, t) in tokens.iter().enumerate() {
        if let Some(rest) = t.strip_prefix("/snap/bin/") {
            let pkg = rest.split('.').next().unwrap_or(rest);
            if !pkg.is_empty() {
                return Some(pkg.to_string());
            }
        }
        if Path::new(t).file_name().and_then(|s| s.to_str()) == Some("snap")
            && tokens.get(i + 1).map(String::as_str) == Some("run")
        {
            if let Some(target) = tokens
                .get(i + 2..)
                .into_iter()
                .flatten()
                .find(|a| !a.starts_with('-'))
            {
                let pkg = target.split('.').next().unwrap_or(target);
                if !pkg.is_empty() {
                    return Some(pkg.to_string());
                }
            }
        }
    }
    None
}

fn detect_appimage_target(meta: &DesktopMeta) -> Option<PathBuf> {
    if !meta.try_exec.is_empty() && meta.try_exec.to_ascii_lowercase().ends_with(".appimage") {
        return Some(PathBuf::from(meta.try_exec.trim()));
    }
    for token in tokenize_exec(&meta.exec) {
        if token.to_ascii_lowercase().ends_with(".appimage") {
            return Some(PathBuf::from(token));
        }
    }
    None
}

fn desktop_files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
        .collect()
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

struct DpkgIndex {
    desktop_owners: HashMap<String, String>,
    binary_owners: HashMap<String, String>,
}

fn insert_usr_merged_alias(map: &mut HashMap<String, String>, path: &str, pkg: &str) {
    map.insert(path.to_string(), pkg.to_string());
    if let Some(rest) = path.strip_prefix("/bin/") {
        map.entry(format!("/usr/bin/{rest}"))
            .or_insert_with(|| pkg.to_string());
    } else if let Some(rest) = path.strip_prefix("/usr/bin/") {
        map.entry(format!("/bin/{rest}"))
            .or_insert_with(|| pkg.to_string());
    }
}

fn dpkg_index(extra_paths: &HashSet<String>) -> DpkgIndex {
    let mut desktop_owners = HashMap::new();
    let mut binary_owners = HashMap::new();
    let Ok(dir) = fs::read_dir("/var/lib/dpkg/info") else {
        return DpkgIndex {
            desktop_owners,
            binary_owners,
        };
    };
    for entry in dir.flatten() {
        let p = entry.path();
        let Some(filename) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(package) = filename.strip_suffix(".list") else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&p) else {
            continue;
        };
        for line in content.lines() {
            if line.ends_with(".desktop") && line.contains("/applications/") {
                desktop_owners.insert(line.to_string(), package.to_string());
            } else if extra_paths.contains(line)
                || line.starts_with("/usr/bin/")
                || line.starts_with("/usr/games/")
                || line.starts_with("/usr/sbin/")
                || line.starts_with("/sbin/")
                || line.starts_with("/bin/")
                || line.starts_with("/usr/local/bin/")
                || line.starts_with("/opt/")
            {
                insert_usr_merged_alias(&mut binary_owners, line, package);
            }
        }
    }
    DpkgIndex {
        desktop_owners,
        binary_owners,
    }
}

#[derive(Clone, Debug)]
struct DpkgMeta {
    version: String,
    size_kib: Option<u64>,
    essential: bool,
    protected: bool,
    package: String,
    architecture: String,
    section: String,
    summary: String,
}

fn dpkg_metadata() -> HashMap<String, DpkgMeta> {
    let mut info = HashMap::new();
    let Ok(out) = Command::new("dpkg-query")
        .args([
            "-W",
            "-f=${db:Status-Abbrev}\t${binary:Package}\t${Version}\t${Installed-Size}\t${Essential}\t${Protected}\t${Package}\t${Architecture}\t${Section}\t${binary:Summary}\n",
        ])
        .output()
    else {
        return info;
    };
    if !out.status.success() {
        return info;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let cols: Vec<&str> = line.splitn(10, '\t').collect();
        if cols.len() < 10 || cols[0].as_bytes().get(1) != Some(&b'i') {
            continue;
        }
        let meta = DpkgMeta {
            version: cols[2].to_string(),
            size_kib: cols[3].parse::<u64>().ok(),
            essential: cols[4].eq_ignore_ascii_case("yes"),
            protected: cols[5].eq_ignore_ascii_case("yes"),
            package: cols[6].to_string(),
            architecture: cols[7].to_string(),
            section: cols[8].to_string(),
            summary: cols[9].to_string(),
        };
        info.insert(cols[1].to_string(), meta);
    }
    info
}

impl DpkgMeta {
    fn protection(&self, id: &str) -> (bool, Option<String>) {
        if self.protected && !self.essential {
            return (true, Some("dpkg Protected 系统保护包".into()));
        }
        protection_status(id, self.essential)
    }
}

pub(crate) fn apt_package_protections() -> HashSet<String> {
    dpkg_metadata()
        .into_iter()
        .filter(|(id, meta)| meta.protection(id).0)
        .flat_map(|(id, meta)| [id, format!("{}:{}", meta.package, meta.architecture)])
        .collect()
}

pub fn protection_status(pkg_id: &str, essential_flag: bool) -> (bool, Option<String>) {
    if essential_flag {
        return (true, Some("dpkg Essential 系统必需核心包".into()));
    }
    let base = pkg_id.split(':').next().unwrap_or(pkg_id);
    const CORE_PROTECTED: &[&str] = &[
        "apt",
        "dpkg",
        "sudo",
        "systemd",
        "systemd-sysv",
        "ubuntu-desktop",
        "ubuntu-desktop-minimal",
        "ubuntu-minimal",
        "ubuntu-standard",
        "gnome-shell",
        "gnome-session",
        "gdm3",
        "libc6",
        "base-files",
        "bash",
        "coreutils",
        "login",
        "passwd",
        "util-linux",
        "mount",
        "network-manager",
        "polkitd",
        "pkexec",
        "policykit-1",
        "udev",
        "init",
        "dbus",
        "xwayland",
    ];
    if CORE_PROTECTED.contains(&base)
        || base.starts_with("linux-image-")
        || base.starts_with("grub-")
    {
        return (true, Some("操作系统或 GNOME 桌面核心组件".into()));
    }
    (false, None)
}

fn dir_size_bytes_bounded(root: &Path, limit: &mut usize) -> u64 {
    if *limit == 0 || !root.exists() {
        return 0;
    }
    let Ok(mut entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut bytes = 0u64;
    while *limit != 0 {
        let Some(entry) = entries.next() else { break };
        *limit -= 1;
        let Ok(entry) = entry else { continue };
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
        } else if ft.is_dir() {
            bytes += dir_size_bytes_bounded(&entry.path(), limit);
        }
    }
    bytes
}

fn discover_user_data(source: Source, id: &str) -> Vec<UserDataPath> {
    if id.is_empty() || id == "." || id == ".." || id.contains('/') {
        return Vec::new();
    }
    let Some(h) = home() else {
        return Vec::new();
    };
    let mut found = Vec::new();
    match source {
        Source::Flatpak => {
            let p = h.join(".var/app").join(id);
            if p.is_dir() && !p.is_symlink() {
                let mut budget = 256;
                let kib = dir_size_bytes_bounded(&p, &mut budget) / 1024;
                found.push(UserDataPath {
                    label: "Flatpak 沙盒用户数据".into(),
                    path: p.display().to_string(),
                    size_kib: Some(kib),
                    safe_to_trash: true,
                });
            }
        }
        Source::Snap => {
            let p = h.join("snap").join(id);
            if p.is_dir() && !p.is_symlink() {
                let mut budget = 256;
                let kib = dir_size_bytes_bounded(&p, &mut budget) / 1024;
                found.push(UserDataPath {
                    label: "Snap 用户数据目录".into(),
                    path: p.display().to_string(),
                    size_kib: Some(kib),
                    safe_to_trash: true,
                });
            }
        }
        Source::Apt | Source::AppImage | Source::Manual => {
            let clean = id
                .split(':')
                .next()
                .unwrap_or(id)
                .trim_end_matches("-bin")
                .trim_end_matches("-stable");
            if clean.len() >= 3 && !clean.contains('/') {
                for (label_name, sub) in [
                    ("用户配置 (~/.config)", ".config"),
                    ("本地数据 (~/.local/share)", ".local/share"),
                    ("应用缓存 (~/.cache)", ".cache"),
                ] {
                    let candidate = h.join(sub).join(clean);
                    if candidate.is_dir() && !candidate.is_symlink() {
                        let mut budget = 256;
                        let kib = dir_size_bytes_bounded(&candidate, &mut budget) / 1024;
                        found.push(UserDataPath {
                            label: label_name.into(),
                            path: candidate.display().to_string(),
                            size_kib: Some(kib),
                            safe_to_trash: false,
                        });
                    }
                }
            }
        }
    }
    found
}

#[derive(Clone)]
struct PairedLauncher {
    launcher_path: String,
    meta: DesktopMeta,
}

pub fn parse_human_size_kib(raw: &str) -> Option<u64> {
    let cleaned = raw.replace('\u{a0}', " ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != ',')
        .unwrap_or(trimmed.len());
    let num_str = trimmed[..split_idx].trim().replace(',', ".");
    let unit = trimmed[split_idx..].trim().to_ascii_lowercase();
    let val = num_str.parse::<f64>().ok()?;
    let kib = match unit.as_str() {
        "b" | "bytes" => val / 1024.0,
        "kb" => val * 1000.0 / 1024.0,
        "kib" | "k" | "" => val,
        "mb" => val * 1_000_000.0 / 1024.0,
        "mib" | "m" => val * 1024.0,
        "gb" => val * 1_000_000_000.0 / 1024.0,
        "gib" | "g" => val * 1024.0 * 1024.0,
        _ => return None,
    };
    Some(kib.round() as u64)
}

/// Check ELF + AppImage magic header bytes without executing the binary.
pub fn is_verified_appimage(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let Ok(read) = file.read(&mut header) else {
        return false;
    };
    if read < 12 || &header[0..4] != b"\x7fELF" {
        return false;
    }
    &header[8..10] == b"AI" || read == 16
}

fn extract_version_from_filename(stem: &str) -> Option<String> {
    for part in stem.split(['-', '_', ' ']) {
        let trimmed = part
            .strip_prefix('v')
            .or_else(|| part.strip_prefix('V'))
            .unwrap_or(part);
        if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit())
            && trimmed.contains('.')
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn resolve_apt_owner<'a>(
    index: &'a DpkgIndex,
    launcher_path: &str,
    exec_path: &str,
) -> Option<(&'a String, &'static str)> {
    if let Some(pkg) = index.desktop_owners.get(launcher_path) {
        return Some((pkg, "dpkg 文件清单直接匹配 (.desktop)"));
    }
    if !exec_path.is_empty() {
        if let Some(pkg) = index.binary_owners.get(exec_path) {
            return Some((pkg, "通过可执行文件路径匹配 dpkg 软件包"));
        }
        if let Ok(canon) = Path::new(exec_path).canonicalize() {
            let canon_str = canon.to_string_lossy().to_string();
            if let Some(pkg) = index.binary_owners.get(&canon_str) {
                return Some((pkg, "解析软链接/alternatives 后匹配 dpkg 软件包"));
            }
        }
    }
    None
}

fn desktop_dirs() -> Vec<(PathBuf, InstallScope)> {
    let mut dirs = vec![
        (
            PathBuf::from("/usr/share/applications"),
            InstallScope::System,
        ),
        (
            PathBuf::from("/usr/local/share/applications"),
            InstallScope::System,
        ),
    ];
    if let Some(root) = home() {
        dirs.push((root.join(".local/share/applications"), InstallScope::User));
    }
    dirs
}

fn local_bin_dirs() -> Vec<(PathBuf, InstallScope)> {
    let mut dirs = vec![(PathBuf::from("/usr/local/bin"), InstallScope::System)];
    if let Some(h) = home() {
        dirs.push((h.join(".local/bin"), InstallScope::User));
    }
    dirs
}

fn is_appimage_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("appimage"))
}

fn is_managed_wrapper(path: &Path) -> bool {
    path.starts_with("/snap")
        || path.starts_with("/var/lib/snapd/snap")
        || path.starts_with("/var/lib/flatpak/exports")
        || home().is_some_and(|h| path.starts_with(h.join(".local/share/flatpak/exports")))
        || matches!(path.to_str(), Some("/usr/bin/snap" | "/usr/bin/flatpak"))
}

fn standalone_executable(path: &Path, index: Option<&DpkgIndex>) -> bool {
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    if is_appimage_path(path)
        || is_appimage_path(&canon)
        || is_managed_wrapper(path)
        || is_managed_wrapper(&canon)
        || index
            .is_some_and(|index| resolve_apt_owner(index, "", &path.to_string_lossy()).is_some())
    {
        return false;
    }
    let Ok(meta) = canon.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return false;
    }
    // Exported Flatpak launchers are scripts. Limit inspection to the script prefix.
    let mut prefix = Vec::new();
    if File::open(&canon)
        .and_then(|file| file.take(4096).read_to_end(&mut prefix))
        .is_ok()
        && prefix.starts_with(b"#!")
    {
        let script = String::from_utf8_lossy(&prefix);
        if script.contains("flatpak run")
            || script.contains("flatpak \"run\"")
            || script.contains("/snap/bin/")
            || script.contains("snap run")
        {
            return false;
        }
    }
    true
}

fn local_entry(path: &Path, scope: InstallScope, cli: bool, confidence: &str) -> AppEntry {
    let id = path.file_name().unwrap_or_default().to_string_lossy();
    let mut app = AppEntry::minimal(Source::Manual, &id, &path.to_string_lossy());
    app.scope = scope;
    app.version = "—".into();
    app.is_cli = cli;
    app.confidence = confidence.into();
    app.user_data = discover_user_data(Source::Manual, &id);
    if cli {
        app.command = app.path.clone();
        app.size_kib = path.metadata().ok().map(|meta| meta.len() / 1024);
    }
    app
}

fn discover_local_software(index: &DpkgIndex, apps: &mut Vec<AppEntry>) {
    let known_paths: HashSet<_> = apps
        .iter()
        .filter_map(|app| Path::new(&app.path).canonicalize().ok())
        .collect();
    if let Ok(entries) = fs::read_dir("/opt") {
        for entry in entries.take(4096).flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !index
                    .binary_owners
                    .contains_key(path.to_string_lossy().as_ref())
                && fs::read_dir(&path)
                    .is_ok_and(|mut children| children.next().is_some_and(|e| e.is_ok()))
            {
                apps.push(local_entry(
                    &path,
                    InstallScope::System,
                    false,
                    "局部定点扫描：/opt 目录（非 APT 管理）",
                ));
            }
        }
    }
    for (dir, scope) in local_bin_dirs() {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.take(4096).flatten() {
                let path = entry.path();
                if path.canonicalize().is_ok_and(|p| known_paths.contains(&p)) {
                    continue;
                }
                if standalone_executable(&path, Some(index)) {
                    apps.push(local_entry(
                        &path,
                        scope,
                        true,
                        "局部定点扫描：本地可执行文件",
                    ));
                }
            }
        }
    }
}

fn scan_desktop_and_apt(
    opts: &ScanOptions,
    apt: bool,
    manual: bool,
    appimage_targets: &mut Vec<PathBuf>,
) -> Vec<AppEntry> {
    let local_paths = if manual && opts.include_cli {
        local_bin_dirs()
            .into_iter()
            .filter_map(|(dir, _)| fs::read_dir(dir).ok())
            .flat_map(|entries| entries.take(4096).flatten())
            .filter_map(|entry| entry.path().canonicalize().ok())
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    } else {
        HashSet::new()
    };
    let index = dpkg_index(&local_paths);
    let dpkg_meta = if apt { dpkg_metadata() } else { HashMap::new() };
    let qualified_ids: HashMap<_, _> = dpkg_meta
        .iter()
        .map(|(id, meta)| (format!("{}:{}", meta.package, meta.architecture), id))
        .collect();
    let mut apps = Vec::new();
    let mut seen_apt_pkgs = HashSet::new();

    for (dir, default_scope) in desktop_dirs() {
        for file in desktop_files(&dir) {
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            let Some(meta) = desktop_parse(&content) else {
                continue;
            };

            if detect_flatpak_from_exec(&meta).is_some() || detect_snap_from_exec(&meta).is_some() {
                continue;
            }

            let launcher_str = file.to_string_lossy().to_string();
            if let Some(appimg_target) = detect_appimage_target(&meta) {
                if manual {
                    appimage_targets.push(appimg_target.clone());
                }
                if appimg_target.is_file() && appimg_target.canonicalize().is_ok() {
                    continue;
                }
                if manual && default_scope == InstallScope::User {
                    apps.push(AppEntry {
                        id: file
                            .file_stem()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string(),
                        name: meta.name,
                        generic_name: meta.generic_name,
                        summary: meta.comment,
                        version: if meta.appimage_version.is_empty() {
                            "—".into()
                        } else {
                            meta.appimage_version
                        },
                        source: Source::Manual,
                        scope: InstallScope::User,
                        path: String::new(),
                        launcher: launcher_str,
                        icon: meta.icon,
                        command: meta.exec,
                        categories: meta.categories,
                        size_kib: None,
                        size_note: String::new(),
                        confidence:
                            "失效的用户桌面快捷方式（目标 AppImage 已不存在，可安全清理快捷方式）"
                                .into(),
                        is_protected: false,
                        protection_reason: None,
                        is_cli: false,
                        broken_launcher: true,
                        duplicate_sources: Vec::new(),
                        user_data: Vec::new(),
                    });
                }
                continue;
            }

            let (exec_path, exec_missing) = executable_from_desktop(&meta.exec, &meta.try_exec);
            let owner_match = resolve_apt_owner(&index, &launcher_str, &exec_path);

            if let Some((pkg_name, reason)) = owner_match {
                if !apt {
                    continue;
                }
                let pkg_name = qualified_ids.get(pkg_name).copied().unwrap_or(pkg_name);
                let Some(pkg_info) = dpkg_meta.get(pkg_name) else {
                    continue;
                };
                seen_apt_pkgs.insert(pkg_name.clone());
                let version = pkg_info.version.clone();
                let size_kib = pkg_info.size_kib;
                let summary = if !meta.comment.is_empty() {
                    meta.comment.clone()
                } else {
                    pkg_info.summary.clone()
                };
                let (is_protected, protection_reason) = pkg_info.protection(pkg_name);
                let user_data = discover_user_data(Source::Apt, pkg_name);
                apps.push(AppEntry {
                    id: pkg_name.clone(),
                    name: meta.name,
                    generic_name: meta.generic_name,
                    summary,
                    version,
                    source: Source::Apt,
                    scope: InstallScope::System,
                    path: exec_path,
                    launcher: launcher_str,
                    icon: meta.icon,
                    command: meta.exec,
                    categories: meta.categories,
                    size_kib,
                    size_note: if size_kib.is_some() {
                        "dpkg 报告的解包体积 (Installed-Size)".into()
                    } else {
                        String::new()
                    },
                    confidence: reason.into(),
                    is_protected,
                    protection_reason,
                    is_cli: false,
                    broken_launcher: false,
                    duplicate_sources: Vec::new(),
                    user_data,
                });
            } else if manual {
                let stem = file
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let confidence = if exec_missing && default_scope == InstallScope::User {
                    "失效的用户快捷方式（目标执行程序不存在，可清理快捷方式）"
                } else if exec_path.starts_with("/opt/") {
                    "位于 /opt 的第三方或独立安装程序（无 dpkg 包归属）"
                } else if default_scope == InstallScope::User {
                    "用户目录下的本地桌面快捷方式（~/.local/share/applications）"
                } else {
                    "系统桌面入口未关联 dpkg 包清单，可能由脚本或源码手动安装"
                };
                let user_data = discover_user_data(Source::Manual, &stem);
                apps.push(AppEntry {
                    id: stem,
                    name: meta.name,
                    generic_name: meta.generic_name,
                    summary: meta.comment,
                    version: "—".into(),
                    source: Source::Manual,
                    scope: default_scope,
                    path: exec_path,
                    launcher: launcher_str,
                    icon: meta.icon,
                    command: meta.exec,
                    categories: meta.categories,
                    size_kib: None,
                    size_note: String::new(),
                    confidence: confidence.into(),
                    is_protected: false,
                    protection_reason: None,
                    is_cli: false,
                    broken_launcher: exec_missing && default_scope == InstallScope::User,
                    duplicate_sources: Vec::new(),
                    user_data,
                });
            }
        }
    }

    if apt && opts.include_cli {
        for (pkg, meta) in &dpkg_meta {
            if seen_apt_pkgs.contains(pkg) {
                continue;
            }
            let base = &meta.package;
            let sec_tail = meta.section.rsplit('/').next().unwrap_or(&meta.section);
            let bin_candidate = format!("/usr/bin/{base}");
            let path = if Path::new(&bin_candidate).is_file() {
                bin_candidate
            } else {
                String::new()
            };
            let (is_protected, protection_reason) = meta.protection(pkg);
            apps.push(AppEntry {
                id: pkg.clone(),
                name: base.to_string(),
                generic_name: "命令行 / 系统软件包".into(),
                summary: meta.summary.clone(),
                version: meta.version.clone(),
                source: Source::Apt,
                scope: InstallScope::System,
                path: path.clone(),
                launcher: String::new(),
                icon: "utilities-terminal-symbolic".into(),
                command: base.to_string(),
                categories: vec![sec_tail.to_string()],
                size_kib: meta.size_kib,
                size_note: "dpkg 报告的解包体积 (Installed-Size)".into(),
                confidence: "dpkg-query 已安装软件包".into(),
                is_protected,
                protection_reason,
                is_cli: true,
                broken_launcher: false,
                duplicate_sources: Vec::new(),
                user_data: Vec::new(),
            });
        }
    }

    if manual && opts.include_cli {
        discover_local_software(&index, &mut apps);
    }
    apps
}

#[derive(Clone)]
struct SnapRecord {
    version: String,
    rev: String,
    notes: String,
}

fn is_protected_snap(name: &str, notes: &str) -> bool {
    notes
        .split(',')
        .any(|n| matches!(n.trim(), "base" | "snapd" | "gadget" | "kernel"))
        || matches!(name, "bare" | "snapd" | "core")
        || name
            .strip_prefix("core")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn is_snap_runtime_or_base(name: &str, notes: &str) -> bool {
    is_protected_snap(name, notes)
        || matches!(name, "gtk-common-themes" | "snap-store-proxy")
        || name.starts_with("gnome-")
        || name.starts_with("kf5-")
        || name.starts_with("kf6-")
        || name.starts_with("mesa-")
}

fn snap_squashfs_size_kib(pkg: &str, rev: &str) -> Option<u64> {
    if rev.is_empty() {
        return None;
    }
    let snap_file = PathBuf::from(format!("/var/lib/snapd/snaps/{pkg}_{rev}.snap"));
    fs::metadata(snap_file).ok().map(|m| m.len() / 1024)
}

fn normalize_snap_icon(raw_icon: &str, pkg: &str) -> String {
    if raw_icon.contains("${SNAP}") {
        let expanded = raw_icon.replace("${SNAP}", &format!("/snap/{pkg}/current"));
        if Path::new(&expanded).is_file() {
            return expanded;
        }
    }
    raw_icon.to_string()
}

fn snap_apps(opts: &ScanOptions) -> Vec<AppEntry> {
    let Ok(output) = Command::new("snap").env("LC_ALL", "C").arg("list").output() else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    let mut records: HashMap<String, SnapRecord> = HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 3 && crate::operations::valid_id(cols[0], &Source::Snap) {
            let notes = cols.get(5).copied().unwrap_or("").to_string();
            records.insert(
                cols[0].to_string(),
                SnapRecord {
                    version: cols[1].to_string(),
                    rev: cols[2].to_string(),
                    notes,
                },
            );
        }
    }

    let mut matched_pkgs = HashSet::new();
    let mut items = Vec::new();
    for file in desktop_files(Path::new("/var/lib/snapd/desktop/applications")) {
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        let Some(meta) = desktop_parse(&content) else {
            continue;
        };
        let stem = file.file_stem().unwrap_or_default().to_string_lossy();
        let pkg = if !meta.snap_name.is_empty() {
            meta.snap_name.as_str()
        } else {
            stem.split('_').next().unwrap_or("")
        };
        let Some(rec) = records.get(pkg) else {
            continue;
        };
        if is_snap_runtime_or_base(pkg, &rec.notes) {
            continue;
        }
        matched_pkgs.insert(pkg.to_string());
        let size_kib = snap_squashfs_size_kib(pkg, &rec.rev);
        let user_data = discover_user_data(Source::Snap, pkg);
        items.push(AppEntry {
            id: pkg.to_string(),
            name: meta.name,
            generic_name: meta.generic_name,
            summary: meta.comment,
            version: rec.version.clone(),
            source: Source::Snap,
            scope: InstallScope::System,
            path: format!("/snap/{pkg}/current"),
            launcher: file.display().to_string(),
            icon: normalize_snap_icon(&meta.icon, pkg),
            command: meta.exec,
            categories: meta.categories,
            size_kib,
            size_note: if size_kib.is_some() {
                "Snap 压缩包镜像体积 (.snap)".into()
            } else {
                String::new()
            },
            confidence: "snap list 与 snapd 桌面启动器匹配".into(),
            is_protected: false,
            protection_reason: None,
            is_cli: false,
            broken_launcher: false,
            duplicate_sources: Vec::new(),
            user_data,
        });
    }

    if opts.include_cli {
        for (pkg, rec) in &records {
            if matched_pkgs.contains(pkg) {
                continue;
            }
            let protected = is_protected_snap(pkg, &rec.notes);
            let size_kib = snap_squashfs_size_kib(pkg, &rec.rev);
            let user_data = discover_user_data(Source::Snap, pkg);
            items.push(AppEntry {
                id: pkg.clone(),
                name: pkg.clone(),
                generic_name: "Snap 命令行包".into(),
                summary: String::new(),
                version: rec.version.clone(),
                source: Source::Snap,
                scope: InstallScope::System,
                path: format!("/snap/{pkg}/current"),
                launcher: String::new(),
                icon: "utilities-terminal-symbolic".into(),
                command: format!("/snap/bin/{pkg}"),
                categories: Vec::new(),
                size_kib,
                size_note: if size_kib.is_some() {
                    "Snap 压缩包镜像体积 (.snap)".into()
                } else {
                    String::new()
                },
                confidence: "专家模式：snap list 已安装命令行组件".into(),
                is_protected: protected,
                protection_reason: protected.then(|| "Snap 基础或核心系统组件".into()),
                is_cli: true,
                broken_launcher: false,
                duplicate_sources: Vec::new(),
                user_data,
            });
        }
    }

    items
}

fn find_flatpak_exported_icon(id: &str, user_scope: bool) -> Option<String> {
    let mut export_roots = Vec::new();
    if user_scope {
        if let Some(h) = home() {
            export_roots.push(h.join(".local/share/flatpak/exports/share/icons/hicolor"));
        }
    }
    export_roots.push(PathBuf::from(
        "/var/lib/flatpak/exports/share/icons/hicolor",
    ));
    for root in export_roots {
        for size_dir in [
            "scalable/apps",
            "128x128/apps",
            "64x64/apps",
            "256x256/apps",
        ] {
            for ext in ["svg", "png"] {
                let candidate = root.join(size_dir).join(format!("{id}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate.display().to_string());
                }
            }
        }
    }
    None
}

fn find_flatpak_exported_desktop(id: &str, user_scope: bool) -> Option<(PathBuf, DesktopMeta)> {
    let mut candidates = Vec::new();
    if user_scope {
        if let Some(h) = home() {
            candidates.push(
                h.join(".local/share/flatpak/exports/share/applications")
                    .join(format!("{id}.desktop")),
            );
        }
    }
    candidates.push(
        PathBuf::from("/var/lib/flatpak/exports/share/applications").join(format!("{id}.desktop")),
    );
    for path in candidates {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Some(meta) = desktop_parse(&raw) {
                return Some((path, meta));
            }
        }
    }
    None
}

fn flatpak_apps(runtime: bool, dependencies: &mut Vec<PathBuf>) -> Vec<AppEntry> {
    let kind = if runtime { "--runtime" } else { "--app" };
    let output = Command::new("flatpak")
        .env("LC_ALL", "C")
        .args([
            "list",
            kind,
            "--columns=application,name,version,installation,size,origin,arch,branch",
        ])
        .output();
    let Ok(output) = output else {
        return vec![];
    };
    if !output.status.success() {
        return vec![];
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() < 4 || cols[0].trim().is_empty() || !cols[0].contains('.') {
                return None;
            }
            let id = cols[0].trim().to_string();
            let user_scope = cols[3].trim() == "user";
            let scope = if user_scope {
                InstallScope::User
            } else {
                InstallScope::System
            };
            if !crate::operations::valid_id(&id, &Source::Flatpak) {
                return None;
            }
            let sub = if runtime { "runtime" } else { "app" };
            let mut location = if user_scope {
                home().map(|h| h.join(".local/share/flatpak").join(sub).join(&id))
            } else {
                Some(PathBuf::from("/var/lib/flatpak").join(sub).join(&id))
            };
            if let (Some(root), Some(arch), Some(branch)) =
                (location.as_mut(), cols.get(6), cols.get(7))
            {
                let valid_component = |part: &str| {
                    !part.is_empty() && part != "." && part != ".." && !part.contains('/')
                };
                let (arch, branch) = (arch.trim(), branch.trim());
                if valid_component(arch) && valid_component(branch) {
                    let arch_dir = root.join(arch);
                    let deployment = arch_dir.join(branch);
                    dependencies.push(arch_dir);
                    dependencies.push(deployment.join("active"));
                    if runtime {
                        *root = deployment;
                    }
                }
            }
            let path = location
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let size_kib = cols.get(4).and_then(|s| parse_human_size_kib(s));
            let origin = cols.get(5).map(|s| s.trim()).unwrap_or("");

            let exported = if runtime {
                None
            } else {
                find_flatpak_exported_desktop(&id, user_scope)
            };
            let name = exported
                .as_ref()
                .map(|(_, m)| m.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    if cols[1].trim().is_empty() {
                        id.clone()
                    } else {
                        cols[1].trim().to_string()
                    }
                });
            let generic_name = exported
                .as_ref()
                .map(|(_, m)| m.generic_name.clone())
                .unwrap_or_default();
            let summary = exported
                .as_ref()
                .map(|(_, m)| m.comment.clone())
                .unwrap_or_default();
            let categories = exported
                .as_ref()
                .map(|(_, m)| m.categories.clone())
                .unwrap_or_default();
            let launcher = exported
                .as_ref()
                .map(|(p, _)| p.display().to_string())
                .unwrap_or_default();
            let icon = find_flatpak_exported_icon(&id, user_scope).unwrap_or_else(|| id.clone());
            let confidence = if origin.is_empty() {
                format!("flatpak list {kind} ({})", scope.label())
            } else {
                format!("flatpak list {kind} · 源 {origin} ({})", scope.label())
            };
            let user_data = if runtime {
                Vec::new()
            } else {
                discover_user_data(Source::Flatpak, &id)
            };

            Some(AppEntry {
                name,
                generic_name,
                summary,
                version: if cols[2].trim().is_empty() {
                    "—".into()
                } else {
                    cols[2].trim().to_string()
                },
                id: id.clone(),
                source: Source::Flatpak,
                scope,
                path,
                launcher,
                icon,
                command: format!("flatpak run {id}"),
                categories,
                size_kib,
                size_note: if size_kib.is_some() {
                    "Flatpak 报告的应用本体体积（不含共享 Runtime）".into()
                } else {
                    String::new()
                },
                confidence,
                is_protected: runtime,
                protection_reason: runtime
                    .then(|| "Flatpak 共享运行环境（可能被多个应用依赖）".into()),
                is_cli: runtime,
                broken_launcher: false,
                duplicate_sources: Vec::new(),
                user_data,
            })
        })
        .collect()
}

fn appimage_roots(opts: &ScanOptions) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(h) = home() {
        for sub in ["Applications", "应用程序", ".local/bin", "bin"] {
            roots.push(h.join(sub));
        }
        if opts.scan_downloads_appimage {
            for sub in ["Downloads", "下载"] {
                roots.push(h.join(sub));
            }
        }
    }
    for custom in &opts.custom_appimage_dirs {
        roots.push(PathBuf::from(custom));
    }

    roots
}

fn paired_appimage_launchers(targets: &mut Vec<PathBuf>) -> HashMap<PathBuf, PairedLauncher> {
    let mut launchers = HashMap::new();
    for (dir, _) in desktop_dirs() {
        let mut files = desktop_files(&dir);
        files.sort();
        for file in files {
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            let Some(meta) = desktop_parse(&content) else {
                continue;
            };
            if detect_flatpak_from_exec(&meta).is_some() || detect_snap_from_exec(&meta).is_some() {
                continue;
            }
            let Some(target) = detect_appimage_target(&meta) else {
                continue;
            };
            if target.is_file() {
                if let Ok(canon) = target.canonicalize() {
                    launchers.insert(
                        canon,
                        PairedLauncher {
                            launcher_path: file.display().to_string(),
                            meta,
                        },
                    );
                }
            }
            targets.push(target);
        }
    }
    launchers
}

fn appimages(opts: &ScanOptions, targets: &mut Vec<PathBuf>) -> Vec<AppEntry> {
    let mut paired_launchers = paired_appimage_launchers(targets);
    let mut visited_files = HashSet::new();
    let mut apps = Vec::new();
    for root in appimage_roots(opts) {
        for path in appimage_probe_paths(&root) {
            if !is_appimage_path(&path) || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                continue;
            }
            let canon = path.canonicalize().unwrap_or(path);
            if visited_files.insert(canon.clone()) {
                let paired = paired_launchers.remove(&canon);
                apps.push(build_appimage_entry(&canon, paired));
            }
            if apps.len() >= 500 {
                break;
            }
        }
        if apps.len() >= 500 {
            break;
        }
    }

    // Also include AppImages referenced by user .desktop files even if stored outside default dirs.
    for (canon_path, paired) in paired_launchers.drain() {
        if visited_files.insert(canon_path.clone()) && canon_path.is_file() {
            apps.push(build_appimage_entry(&canon_path, Some(paired)));
        }
    }
    apps
}

fn build_appimage_entry(path: &Path, paired: Option<PairedLauncher>) -> AppEntry {
    let raw_stem = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let verified = is_verified_appimage(path);
    let size_kib = path.metadata().ok().map(|m| m.len() / 1024);
    let (name, generic_name, summary, version, launcher, icon, categories) = if let Some(p) = paired
    {
        let ver = if !p.meta.appimage_version.is_empty() {
            p.meta.appimage_version
        } else {
            extract_version_from_filename(&raw_stem).unwrap_or_else(|| "—".into())
        };
        let ic = if p.meta.icon.is_empty() {
            "application-x-executable".into()
        } else {
            p.meta.icon
        };
        (
            p.meta.name,
            p.meta.generic_name,
            p.meta.comment,
            ver,
            p.launcher_path,
            ic,
            p.meta.categories,
        )
    } else {
        let ver = extract_version_from_filename(&raw_stem).unwrap_or_else(|| "—".into());
        (
            raw_stem.clone(),
            "便携式 AppImage 应用".into(),
            String::new(),
            ver,
            String::new(),
            "application-x-executable".into(),
            Vec::new(),
        )
    };
    let confidence = if verified {
        if launcher.is_empty() {
            "已校验 ELF/AppImage 文件头签名".into()
        } else {
            "已校验 AppImage 文件头并关联桌面快捷方式".into()
        }
    } else {
        "后缀为 .AppImage（未检测到标准 ELF 头，请谨慎核实）".into()
    };
    let user_data = discover_user_data(Source::AppImage, &raw_stem);
    AppEntry {
        id: raw_stem,
        name,
        generic_name,
        summary,
        version,
        source: Source::AppImage,
        scope: InstallScope::User,
        path: path.display().to_string(),
        launcher,
        icon,
        command: path.display().to_string(),
        categories,
        size_kib,
        size_note: "AppImage 单文件实际磁盘体积".into(),
        confidence,
        is_protected: false,
        protection_reason: None,
        is_cli: false,
        broken_launcher: false,
        duplicate_sources: Vec::new(),
        user_data,
    }
}

fn appimage_probe_paths(root: &Path) -> Vec<PathBuf> {
    const MAX_ENTRIES: usize = 4096;
    let mut paths = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return paths;
    };
    let mut remaining = MAX_ENTRIES;
    let mut dirs = Vec::new();
    for entry in entries.take(MAX_ENTRIES) {
        remaining -= 1;
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            dirs.push(entry.path());
        } else if is_appimage_path(&entry.path()) {
            paths.push(entry.path());
        }
    }
    dirs.sort_unstable();
    for dir in dirs {
        if remaining == 0 {
            break;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.take(remaining) {
                remaining -= 1;
                let Ok(entry) = entry else { continue };
                if is_appimage_path(&entry.path()) {
                    paths.push(entry.path());
                }
            }
        }
        paths.push(dir);
    }
    paths.sort_unstable();
    paths
}

fn canonical_app_key(app: &AppEntry) -> String {
    let name_norm: String = app
        .name
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if name_norm.len() >= 2 {
        return name_norm;
    }
    app.id
        .rsplit('.')
        .next()
        .unwrap_or(&app.id)
        .split(':')
        .next()
        .unwrap_or(&app.id)
        .to_lowercase()
}

fn annotate_multi_source_duplicates(apps: &mut [AppEntry]) {
    let mut by_key: HashMap<String, Vec<Source>> = HashMap::new();
    for app in apps.iter() {
        let key = canonical_app_key(app);
        if key.is_empty() {
            continue;
        }
        let list = by_key.entry(key).or_default();
        if !list.contains(&app.source) {
            list.push(app.source);
        }
    }
    for app in apps.iter_mut() {
        app.duplicate_sources.clear();
        let key = canonical_app_key(app);
        if let Some(sources) = by_key.get(&key) {
            if sources.len() > 1 {
                app.duplicate_sources = sources.iter().map(|s| s.label().to_string()).collect();
            }
        }
    }
}

/// Default inventory scan reading user settings if present.
pub fn scan_apps() -> Vec<AppEntry> {
    let settings = Settings::load();
    scan_apps_with_options(&ScanOptions::from_settings(&settings))
}

/// Configurable inventory scan: never elevates privileges, modifies packages, or deletes files.
pub fn scan_apps_with_options(opts: &ScanOptions) -> Vec<AppEntry> {
    scan_incremental(opts).apps
}

pub fn export_apps_json(apps: &[AppEntry]) -> Result<String, String> {
    serde_json::to_string_pretty(apps).map_err(|e| e.to_string())
}

pub fn export_apps_csv(apps: &[AppEntry]) -> String {
    use std::fmt::Write;
    let mut out = String::from("名称,包ID,来源,范围,版本,体积KiB,路径\n");
    let escape = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    for app in apps {
        let _ = writeln!(
            out,
            "{},{},{},{},{},{},{}",
            escape(&app.name),
            escape(&app.id),
            escape(app.source.label()),
            escape(app.scope.label()),
            escape(&app.version),
            app.size_kib
                .map(|size| size.to_string())
                .unwrap_or_default(),
            escape(&app.path)
        );
    }
    out
}

pub fn export_apps_tsv(apps: &[AppEntry]) -> String {
    use std::fmt::Write;
    let mut out = String::from("名称\t包ID\t来源\t版本\t路径\n");
    let escape = |s: &str| s.replace(['\t', '\r', '\n'], " ");
    for app in apps {
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}",
            escape(&app.name),
            escape(&app.id),
            app.source.label(),
            escape(&app.version),
            escape(&app.path)
        );
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    pub(crate) struct Fixture(PathBuf);

    impl Fixture {
        pub(crate) fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let path =
                    std::env::temp_dir().join(format!("pakscope-test-{}-{id}", std::process::id()));
                match fs::DirBuilder::new().mode(0o700).create(&path) {
                    Ok(()) => return Self(path.canonicalize().unwrap()),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create test fixture: {e}"),
                }
            }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exports_preserve_json_and_escape_delimited_fields() {
        let mut app = AppEntry::minimal(Source::Manual, "literal-id", "/tmp/one\ttwo\nthree");
        app.name = "A, \"B\"\r\nC".into();
        app.size_kib = Some(42);
        let apps = vec![app];
        let json: Vec<AppEntry> = serde_json::from_str(&export_apps_json(&apps).unwrap()).unwrap();
        assert_eq!(json[0].path, apps[0].path);
        assert_eq!(json[0].name, apps[0].name);
        let csv = export_apps_csv(&apps);
        assert!(csv.contains("\"A, \"\"B\"\"\r\nC\",\"literal-id\""));
        assert!(csv.contains(",42,\"/tmp/one\ttwo\nthree\""));
        let tsv = export_apps_tsv(&apps);
        let rows: Vec<_> = tsv.lines().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1].split('\t').collect::<Vec<_>>(),
            [
                "A, \"B\"  C",
                "literal-id",
                Source::Manual.label(),
                "1.0",
                "/tmp/one two three"
            ]
        );
        assert_eq!(export_apps_json(&[]).unwrap(), "[]");
    }

    #[test]
    fn scan_options_default_to_cache_and_follow_settings() {
        assert!(ScanOptions::default().use_cache);
        assert!(serde_json::from_str::<ScanOptions>("{}").unwrap().use_cache);
        let settings = Settings {
            incremental_cache: false,
            ..Settings::default()
        };
        assert!(!ScanOptions::from_settings(&settings).use_cache);
    }

    #[test]
    fn desktop_language_and_flags() {
        let item = desktop_parse(
            "[Desktop Entry]\nType=Application\nName=Example\nName[zh_CN]=示例\nComment[zh_CN]=测试工具\nCategories=Utility;System;\nIcon=example\nExec=example %U\n",
        )
        .unwrap();
        assert_eq!(item.name, "示例");
        assert_eq!(item.comment, "测试工具");
        assert_eq!(item.categories, vec!["Utility", "System"]);
        assert!(
            desktop_parse("[Desktop Entry]\nType=Application\nName=Hidden\nNoDisplay=true\n")
                .is_none()
        );
        assert!(desktop_parse("[Desktop Entry]\nType=Link\nName=Site\n").is_none());
    }

    #[test]
    fn exec_tokenizer_handles_env_and_quotes() {
        assert_eq!(
            extract_command_token("env BAMF_DESKTOP_FILE_HINT=/foo.desktop /snap/bin/firefox %u")
                .as_deref(),
            Some("/snap/bin/firefox")
        );
        assert_eq!(
            extract_command_token("\"/opt/My App/launcher\" --flag %F").as_deref(),
            Some("/opt/My App/launcher")
        );
        assert_eq!(
            executable_from_desktop("/does/not/exist %f", ""),
            (String::new(), true)
        );
        assert_eq!(executable_from_desktop("", ""), (String::new(), false));
    }

    #[test]
    fn detect_flatpak_and_snap_wrappers() {
        let fp = desktop_parse(
            "[Desktop Entry]\nType=Application\nName=GIMP\nExec=/usr/bin/flatpak run --branch=stable org.gimp.GIMP @@u %U @@\n",
        )
        .unwrap();
        assert_eq!(
            detect_flatpak_from_exec(&fp).as_deref(),
            Some("org.gimp.GIMP")
        );

        let sn = desktop_parse(
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=env BAMF=1 /snap/bin/firefox %u\n",
        )
        .unwrap();
        assert_eq!(detect_snap_from_exec(&sn).as_deref(), Some("firefox"));
    }

    #[test]
    fn parse_human_sizes_accurately() {
        assert_eq!(parse_human_size_kib("100 KiB"), Some(100));
        assert_eq!(parse_human_size_kib("1.5 MiB"), Some(1536));
        assert_eq!(parse_human_size_kib("142.4\u{a0}MB"), Some(139063));
        assert_eq!(parse_human_size_kib(""), None);
    }

    #[test]
    fn source_labels_and_protection() {
        assert_eq!(Source::Apt.label(), "APT / DEB");
        assert_eq!(Source::Manual.as_key(), "manual");
        assert!(protection_status("gnome-shell:amd64", false).0);
        assert!(protection_status("custom-tool", true).0);
        assert!(!protection_status("gimp:amd64", false).0);
    }
}
