//! PakScope 0.3 — low-power incremental Linux application inventory & safe uninstaller.
mod history_ui;
mod settings_ui;
mod ui_common;
mod uninstall_ui;
mod updater_ui;

use crate::ui_common::{
    apply_theme, bind_dark_class, clear, copy_to_clipboard, format_size_kib, icon_button, label,
    message, open_path_in_file_manager, spawn_bg,
};
use adw::gtk;
use adw::prelude::*;
use gtk::glib;
use pakscope::operations::{inspect_app_files, RemovalMode};
use pakscope::scanner::{
    cache_path, clear_scan_cache, export_apps_csv, export_apps_json, export_apps_tsv,
    scan_directory_targeted, scan_full_and_cache, scan_incremental, scan_source_targeted, AppEntry,
    ScanMode, ScanOptions, ScanReport, Source,
};
use pakscope::settings::Settings;
use pakscope::updater::CURRENT_VERSION;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

const STYLES: &str = include_str!("../assets/style.css");

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewFilter {
    All,
    Desktop,
    CliAndSystem,
    Duplicates,
    Broken,
    Protected,
}

#[derive(Clone)]
enum ScanRequest {
    Incremental,
    Full,
    Source(Source),
    Directory(PathBuf),
}

fn source_index(app: &AppEntry) -> u32 {
    match app.source {
        Source::Apt => 1,
        Source::Snap => 2,
        Source::Flatpak => 3,
        Source::AppImage => 4,
        Source::Manual => 5,
    }
}

fn update_row_icon(img: &gtk::Image, app: &AppEntry) {
    if app.icon.starts_with('/') && Path::new(&app.icon).is_file() {
        img.set_from_file(Some(&app.icon));
    } else {
        let fallback = match app.source {
            Source::Apt if app.is_cli => "utilities-terminal-symbolic",
            Source::Snap if app.is_cli => "utilities-terminal-symbolic",
            Source::Flatpak if app.is_cli => "application-x-addon-symbolic",
            _ => "application-x-executable-symbolic",
        };
        img.set_icon_name(Some(if app.icon.is_empty() {
            fallback
        } else {
            &app.icon
        }));
    }
}

fn add_flag_chip(container: &gtk::Box, text: &str, class: &str) {
    let chip = label(text, "flag-chip");
    chip.add_css_class(class);
    chip.set_valign(gtk::Align::Center);
    container.append(&chip);
}

fn format_scan_mode(mode: &ScanMode, refreshed: &[Source]) -> String {
    match mode {
        ScanMode::CacheHit => "缓存直出（零扫描）".into(),
        ScanMode::Incremental => {
            if refreshed.is_empty() {
                "缓存直出（零扫描）".into()
            } else {
                let names: Vec<_> = refreshed.iter().map(Source::label).collect();
                format!("增量刷新（{}）", names.join(" / "))
            }
        }
        ScanMode::Full => "全量重建缓存".into(),
        ScanMode::TargetedSource(src) => format!("定点扫描 · {}", src.label()),
        ScanMode::TargetedDirectory(dir) => format!("定点目录 · {dir}"),
    }
}

fn summary_line(apps: &[AppEntry]) -> String {
    let mut counts = [0usize; 6];
    let mut total_kib = 0u64;
    for item in apps {
        counts[source_index(item) as usize] += 1;
        if let Some(k) = item.size_kib {
            total_kib = total_kib.saturating_add(k);
        }
    }
    let size_text = if total_kib > 0 {
        format!("  ·  估算总体积 {}", format_size_kib(Some(total_kib)))
    } else {
        String::new()
    };
    format!(
        "共 {} 项  ·  APT {}  ·  Snap {}  ·  Flatpak {}  ·  AppImage {}  ·  手动/本地 {}{}",
        apps.len(),
        counts[1],
        counts[2],
        counts[3],
        counts[4],
        counts[5],
        size_text
    )
}

fn info_row(title: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 3);
    row.add_css_class("information-row");
    row.append(&label(title, "info-label"));
    let content = label(if value.is_empty() { "未确定" } else { value }, "info-value");
    content.set_wrap(true);
    content.set_selectable(true);
    row.append(&content);
    row
}

fn show_app_files_dialog(parent: &adw::ApplicationWindow, app: &AppEntry) {
    let dialog = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title(format!("{} · 已安装文件与关联路径", app.name))
        .default_width(760)
        .default_height(580)
        .build();
    bind_dark_class(&dialog);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 10);
    layout.set_margin_start(16);
    layout.set_margin_end(16);
    layout.set_margin_top(14);
    layout.set_margin_bottom(14);

    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("过滤文件路径…"));
    search.set_hexpand(true);
    top.append(&search);

    let count_lbl = label("正在读取…", "muted");
    count_lbl.set_valign(gtk::Align::Center);
    top.append(&count_lbl);

    let copy_btn = gtk::Button::with_label("复制当前列表");
    copy_btn.set_sensitive(false);
    top.append(&copy_btn);
    layout.append(&top);

    let view = gtk::TextView::new();
    view.set_editable(false);
    view.set_cursor_visible(false);
    view.set_monospace(true);
    view.set_left_margin(12);
    view.set_right_margin(12);
    view.set_top_margin(10);
    view.set_bottom_margin(10);
    view.set_wrap_mode(gtk::WrapMode::None);
    view.buffer().set_text("正在读取文件清单，请稍候…");

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&view));
    layout.append(&scroll);

    let all_lines = Rc::new(RefCell::new(Vec::<String>::new()));

    {
        let all_lines = all_lines.clone();
        let view = view.clone();
        let count_lbl = count_lbl.clone();
        search.connect_search_changed(move |entry| {
            let needle = entry.text().trim().to_lowercase();
            let lines = all_lines.borrow();
            if lines.is_empty() {
                return;
            }
            let filtered: Vec<&str> = lines
                .iter()
                .filter(|line| needle.is_empty() || line.to_lowercase().contains(&needle))
                .map(String::as_str)
                .collect();
            count_lbl.set_text(&format!("{} / {} 项", filtered.len(), lines.len()));
            view.buffer().set_text(&filtered.join("\n"));
        });
    }

    {
        let view = view.clone();
        let count_lbl = count_lbl.clone();
        copy_btn.connect_clicked(move |_| {
            let buf = view.buffer();
            let text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
            copy_to_clipboard(&text);
            count_lbl.set_text("已复制清单");
        });
    }

    let app_item = app.clone();
    {
        let all_lines = all_lines.clone();
        let view = view.clone();
        let count_lbl = count_lbl.clone();
        let copy_btn = copy_btn.clone();
        spawn_bg(
            move || inspect_app_files(&app_item),
            move |res| match res {
                Some(Ok(lines)) => {
                    if lines.is_empty() {
                        count_lbl.set_text("0 项");
                        view.buffer().set_text("未检测到具体文件路径。");
                    } else {
                        count_lbl.set_text(&format!("共 {} 项", lines.len()));
                        view.buffer().set_text(&lines.join("\n"));
                        *all_lines.borrow_mut() = lines;
                        copy_btn.set_sensitive(true);
                    }
                }
                Some(Err(err)) => {
                    count_lbl.set_text("读取失败");
                    view.buffer().set_text(&err);
                }
                None => {
                    count_lbl.set_text("读取中断");
                    view.buffer().set_text("读取文件清单的后台线程意外中断。");
                }
            },
        );
    }

    dialog.set_child(Some(&layout));
    dialog.present();
}

fn can_uninstall_action(app: &AppEntry) -> bool {
    if app.is_protected {
        return false;
    }
    match app.source {
        Source::Apt | Source::Snap | Source::Flatpak | Source::AppImage => true,
        Source::Manual => {
            !app.launcher.is_empty()
                && app.launcher.contains("/.local/share/applications/")
                && Path::new(&app.launcher).is_file()
        }
    }
}

fn detail_content(
    parent: &adw::ApplicationWindow,
    app: &AppEntry,
    settings: &Rc<RefCell<Settings>>,
    on_removed: &Rc<dyn Fn(Source)>,
) -> gtk::Box {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.add_css_class("detail-body");

    // Identity header
    let identity = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let iconwrap = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    iconwrap.add_css_class("app-icon");
    let big_icon = gtk::Image::new();
    big_icon.set_pixel_size(36);
    update_row_icon(&big_icon, app);
    iconwrap.append(&big_icon);
    identity.append(&iconwrap);

    let titles = gtk::Box::new(gtk::Orientation::Vertical, 5);
    titles.set_hexpand(true);
    let name = label(&app.name, "detail-name");
    name.set_wrap(true);
    titles.append(&name);

    let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let source = label(app.source.label(), "source-chip");
    source.add_css_class(&format!("source-{}", app.source.as_key()));
    chips.append(&source);
    add_flag_chip(&chips, app.scope.label(), "chip-scope");
    if app.is_cli {
        add_flag_chip(&chips, "CLI / 系统组件", "chip-cli");
    }
    if app.is_protected {
        add_flag_chip(&chips, "受保护", "chip-protected");
    }
    titles.append(&chips);
    identity.append(&titles);
    body.append(&identity);

    if !app.summary.is_empty() || !app.generic_name.is_empty() {
        let desc_text = if !app.summary.is_empty() {
            app.summary.as_str()
        } else {
            app.generic_name.as_str()
        };
        let desc = label(desc_text, "muted");
        desc.set_wrap(true);
        body.append(&desc);
    }

    // Status banners
    if app.is_protected {
        let reason = app
            .protection_reason
            .as_deref()
            .unwrap_or("操作系统或桌面核心保护包");
        let b = label(
            &format!("🛡️ 安全锁已启用：{reason}。为防止系统损坏，图形界面禁止直接卸载。"),
            "banner-box",
        );
        b.add_css_class("banner-warning");
        b.set_wrap(true);
        body.append(&b);
    }
    if !app.duplicate_sources.is_empty() {
        let b = label(
            &format!(
                "🔁 检测到多来源重复安装：{}。请注意区分各来源的独立版本与数据目录。",
                app.duplicate_sources.join(" + ")
            ),
            "banner-box",
        );
        b.add_css_class("banner-info");
        b.set_wrap(true);
        body.append(&b);
    }
    if app.broken_launcher {
        let b = label(
            "⚠️ 该桌面启动器指向的执行文件当前不存在或不可访问（损坏启动器）。",
            "banner-box",
        );
        b.add_css_class("banner-danger");
        b.set_wrap(true);
        body.append(&b);
    }

    let size_text = match (app.size_kib, app.size_note.is_empty()) {
        (Some(_), false) => format!("{}（{}）", format_size_kib(app.size_kib), app.size_note),
        (Some(_), true) => format_size_kib(app.size_kib),
        (None, false) => app.size_note.clone(),
        (None, true) => "未提供".into(),
    };
    let categories = if app.categories.is_empty() {
        "未分类".into()
    } else {
        app.categories.join(" · ")
    };

    for (title, value) in [
        ("软件包 / 应用 ID", app.id.as_str()),
        ("版本", app.version.as_str()),
        ("安装范围", app.scope.label()),
        ("安装来源与识别依据", app.confidence.as_str()),
        ("执行文件 / 安装路径", app.path.as_str()),
        ("桌面启动器", app.launcher.as_str()),
        ("启动命令（仅展示）", app.command.as_str()),
        ("安装体积", size_text.as_str()),
        ("分类", categories.as_str()),
    ] {
        body.append(&info_row(title, value));
    }

    // User data / sandbox paths
    if !app.user_data.is_empty() {
        body.append(&label("关联用户数据与沙盒目录", "panel-title"));
        for item in &app.user_data {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
            card.add_css_class("userdata-card");
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = label(
                &format!("{} · {}", item.label, format_size_kib(item.size_kib)),
                "app-name",
            );
            title.set_hexpand(true);
            top.append(&title);
            if item.safe_to_trash {
                add_flag_chip(&top, "专属可安全回收", "chip-scope");
            } else {
                add_flag_chip(&top, "默认保留", "chip-cli");
            }
            card.append(&top);

            let path_lbl = label(&item.path, "muted");
            path_lbl.set_wrap(true);
            path_lbl.set_selectable(true);
            card.append(&path_lbl);

            let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let open_ud = gtk::Button::with_label("打开目录");
            open_ud.add_css_class("flat");
            let p_open = item.path.clone();
            open_ud.set_sensitive(Path::new(&p_open).exists());
            open_ud.connect_clicked(move |_| open_path_in_file_manager(&p_open));

            let copy_ud = gtk::Button::with_label("复制路径");
            copy_ud.add_css_class("flat");
            let p_copy = item.path.clone();
            copy_ud.connect_clicked(move |_| copy_to_clipboard(&p_copy));

            btn_row.append(&open_ud);
            btn_row.append(&copy_ud);
            card.append(&btn_row);
            body.append(&card);
        }
    }

    // Action buttons
    let actions = gtk::FlowBox::new();
    actions.set_selection_mode(gtk::SelectionMode::None);
    actions.set_column_spacing(7);
    actions.set_row_spacing(7);

    let copy = gtk::Button::with_label("复制路径");
    copy.add_css_class("pill");
    copy.set_sensitive(!app.path.is_empty());
    {
        let copy_path = app.path.clone();
        copy.connect_clicked(move |_| copy_to_clipboard(&copy_path));
    }
    actions.append(&copy);

    let open = gtk::Button::with_label("打开目录");
    open.add_css_class("pill");
    open.set_sensitive(Path::new(&app.path).exists());
    {
        let browse_path = app.path.clone();
        open.connect_clicked(move |_| open_path_in_file_manager(&browse_path));
    }
    actions.append(&open);

    let files_btn = gtk::Button::with_label("查看全部文件");
    files_btn.add_css_class("pill");
    {
        let win = parent.clone();
        let app_copy = app.clone();
        files_btn.connect_clicked(move |_| show_app_files_dialog(&win, &app_copy));
    }
    actions.append(&files_btn);

    if !app.launcher.is_empty() {
        let launcher = gtk::Button::with_label("定位启动器");
        launcher.add_css_class("pill");
        launcher.set_sensitive(Path::new(&app.launcher).exists());
        let launcher_path = app.launcher.clone();
        launcher.connect_clicked(move |_| open_path_in_file_manager(&launcher_path));
        actions.append(&launcher);
    }

    if can_uninstall_action(app) {
        let label_text = if app.source == Source::Manual {
            "清理个人快捷方式"
        } else {
            "安全卸载"
        };
        let remove = gtk::Button::with_label(label_text);
        remove.add_css_class("destructive-action");
        {
            let win = parent.clone();
            let item = app.clone();
            let settings = settings.clone();
            let on_removed = on_removed.clone();
            remove.connect_clicked(move |_| {
                let dirs = settings.borrow().custom_appimage_dirs.clone();
                uninstall_ui::open(
                    &win,
                    &item,
                    RemovalMode::KeepConfig,
                    dirs,
                    on_removed.clone(),
                );
            });
        }
        actions.append(&remove);

        if app.source == Source::Apt {
            let purge = gtk::Button::with_label("清除配置并卸载");
            purge.add_css_class("destructive-action");
            let win = parent.clone();
            let item = app.clone();
            let settings = settings.clone();
            let on_removed = on_removed.clone();
            purge.connect_clicked(move |_| {
                let dirs = settings.borrow().custom_appimage_dirs.clone();
                uninstall_ui::open(&win, &item, RemovalMode::Purge, dirs, on_removed.clone());
            });
            actions.append(&purge);
        }
    } else if app.is_protected {
        let locked = gtk::Button::with_label("受保护（禁止卸载）");
        locked.set_sensitive(false);
        if let Some(ref reason) = app.protection_reason {
            locked.set_tooltip_text(Some(reason));
        }
        actions.append(&locked);
    }

    body.append(&actions);
    body
}

fn show_details(
    parent: &adw::ApplicationWindow,
    panel: &gtk::Box,
    pane: &gtk::Paned,
    selection: &gtk::SingleSelection,
    app: &AppEntry,
    settings: &Rc<RefCell<Settings>>,
    on_removed: &Rc<dyn Fn(Source)>,
) {
    if parent.width() > 0 && parent.width() < 900 {
        let dialog = gtk::Window::builder()
            .transient_for(parent)
            .modal(true)
            .title(format!("{} · 应用详情", app.name))
            .default_width(500)
            .default_height(640)
            .build();
        bind_dark_class(&dialog);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_child(Some(&detail_content(parent, app, settings, on_removed)));
        dialog.set_child(Some(&scroll));
        dialog.present();
        return;
    }

    clear(panel);
    let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    head.add_css_class("detail-header");
    let heading = label("软件详情", "panel-title");
    heading.set_hexpand(true);
    head.append(&heading);

    let close = icon_button("window-close-symbolic", "关闭详情");
    {
        let panel_close = panel.clone();
        let selection_close = selection.clone();
        let host_close = pane.clone();
        close.connect_clicked(move |_| {
            panel_close.set_visible(false);
            selection_close.set_selected(gtk::INVALID_LIST_POSITION);
            host_close.set_position(1200);
        });
    }
    head.append(&close);
    panel.append(&head);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&detail_content(parent, app, settings, on_removed)));
    panel.append(&scroll);
    panel.set_visible(true);
    let target_pos = (pane.width() - 360).max(400);
    pane.set_position(target_pos);
}

#[derive(Clone)]
struct FilterWidgets {
    selection: gtk::SingleSelection,
    scroll: gtk::ScrolledWindow,
    empty_box: gtk::Box,
    visible_items: Rc<RefCell<Vec<AppEntry>>>,
    count_lbl: gtk::Label,
    panel: gtk::Box,
    view_filter: Rc<Cell<ViewFilter>>,
}

fn refill_list(
    widgets: &FilterWidgets,
    all_apps: &[AppEntry],
    query: &str,
    source_filter: u32,
    sort_mode: u32,
) {
    let needle = query.trim().to_lowercase();
    let view = widgets.view_filter.get();

    let mut filtered: Vec<AppEntry> = all_apps
        .iter()
        .filter(|a| {
            let matches_view = match view {
                ViewFilter::All => true,
                ViewFilter::Desktop => !a.is_cli,
                ViewFilter::CliAndSystem => a.is_cli,
                ViewFilter::Duplicates => !a.duplicate_sources.is_empty(),
                ViewFilter::Broken => a.broken_launcher,
                ViewFilter::Protected => a.is_protected,
            };
            let matches_source = source_filter == 0 || source_index(a) == source_filter;
            let matches_query = needle.is_empty()
                || [&a.name, &a.generic_name, &a.id, &a.path, &a.version, &a.summary]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&needle));
            matches_view && matches_source && matches_query
        })
        .cloned()
        .collect();

    match sort_mode {
        1 => filtered.sort_by(|a, b| b.name.to_lowercase().cmp(&a.name.to_lowercase())),
        2 => filtered.sort_by(|a, b| {
            b.size_kib
                .unwrap_or(0)
                .cmp(&a.size_kib.unwrap_or(0))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }),
        3 => filtered.sort_by_key(|a| (source_index(a), a.name.to_lowercase())),
        _ => filtered.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
    }

    let len = filtered.len();
    widgets.panel.set_visible(false);
    *widgets.visible_items.borrow_mut() = filtered;

    // Build lightweight string keys so ListView only instantiates visible row widgets.
    let keys: Vec<String> = (0..len).map(|i| i.to_string()).collect();
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    widgets.selection.set_model(Some(&model));
    widgets.selection.set_selected(gtk::INVALID_LIST_POSITION);

    widgets.count_lbl.set_text(&format!("{len} 项"));
    widgets.scroll.set_visible(len > 0);
    widgets.empty_box.set_visible(len == 0);
}

fn show_export_dialog(window: &adw::ApplicationWindow, data: &Rc<RefCell<Vec<AppEntry>>>) {
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message("导出软件资产清单")
        .detail("选择导出格式（将导出当前已扫描到的全部记录，包含来源、版本、路径及体积估算）：")
        .buttons(["取消", "JSON (.json)", "CSV (.csv)", "TSV (.tsv)"])
        .cancel_button(0)
        .build();

    let win = window.clone();
    let data = data.clone();
    dialog.choose(Some(window), None::<&gtk::gio::Cancellable>, move |resp| {
        let (ext, default_name) = match resp {
            Ok(1) => ("json", "pakscope-apps.json"),
            Ok(2) => ("csv", "pakscope-apps.csv"),
            Ok(3) => ("tsv", "pakscope-apps.tsv"),
            _ => return,
        };
        let file_dialog = gtk::FileDialog::new();
        file_dialog.set_title("保存软件清单");
        file_dialog.set_initial_name(Some(default_name));
        let apps = data.borrow().clone();
        let win_inner = win.clone();
        file_dialog.save(Some(&win), None::<&gtk::gio::Cancellable>, move |res| {
            if let Ok(file) = res {
                if let Some(path) = file.path() {
                    let content_res = match ext {
                        "json" => export_apps_json(&apps),
                        "csv" => Ok(export_apps_csv(&apps)),
                        _ => Ok(export_apps_tsv(&apps)),
                    };
                    match content_res
                        .and_then(|txt| std::fs::write(&path, txt).map_err(|e| e.to_string()))
                    {
                        Ok(()) => message(&win_inner, "导出完成", &path.display().to_string()),
                        Err(err) => message(&win_inner, "导出失败", &err),
                    }
                }
            }
        });
    });
}

fn show_diagnostics(
    window: &adw::ApplicationWindow,
    data: &Rc<RefCell<Vec<AppEntry>>>,
    last_report: &Rc<RefCell<Option<ScanReport>>>,
    settings: &Rc<RefCell<Settings>>,
) {
    let apps = data.borrow();
    let cli_count = apps.iter().filter(|a| a.is_cli).count();
    let dup_count = apps.iter().filter(|a| !a.duplicate_sources.is_empty()).count();
    let broken_count = apps.iter().filter(|a| a.broken_launcher).count();
    let protected_count = apps.iter().filter(|a| a.is_protected).count();

    let scan_info = if let Some(rep) = last_report.borrow().as_ref() {
        let refreshed: Vec<_> = rep.refreshed_sources.iter().map(Source::label).collect();
        let reused: Vec<_> = rep.reused_sources.iter().map(Source::label).collect();
        format!(
            "最近扫描模式：{}\n耗时：{} ms  ·  快照时间：{}\n重新扫描来源：{}\n缓存复用来源：{}",
            format_scan_mode(&rep.mode, &rep.refreshed_sources),
            rep.elapsed_ms,
            if rep.cached_at.is_empty() {
                "未知"
            } else {
                &rep.cached_at
            },
            if refreshed.is_empty() {
                "无（全缓存命中）".into()
            } else {
                refreshed.join("、")
            },
            if reused.is_empty() {
                "无".into()
            } else {
                reused.join("、")
            }
        )
    } else {
        "尚未完成首次扫描。".into()
    };

    let cache_loc = cache_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "未定位".into());
    let s = settings.borrow();
    let body = format!(
        "{scan_info}\n\n{}\nCLI / 系统包：{cli_count}  ·  受保护核心：{protected_count}  ·  多源重复：{dup_count}  ·  损坏启动器：{broken_count}\n\n预览全部包：{}\n低功耗增量缓存：{}\n缓存文件：{cache_loc}",
        summary_line(&apps),
        if s.include_cli_packages { "已开启" } else { "仅桌面应用" },
        if s.incremental_cache { "已开启" } else { "已关闭" }
    );
    message(window, "扫描诊断与低功耗缓存状态", &body);
}

fn sidebar_filter_button(
    text: &str,
    icon: &str,
) -> (gtk::Button, gtk::Label) {
    let button = gtk::Button::new();
    button.add_css_class("sidebar-button");
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    body.append(&ui_common::image(icon, 16));
    let title = label(text, "sidebar-button-label");
    title.set_hexpand(true);
    body.append(&title);
    let badge = label("0", "sidebar-badge");
    body.append(&badge);
    button.set_child(Some(&body));
    (button, badge)
}

fn sidebar_action(text: &str, icon: &str) -> gtk::Button {
    let button = gtk::Button::new();
    button.add_css_class("sidebar-button");
    let body = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    body.append(&ui_common::image(icon, 16));
    let title = label(text, "sidebar-button-label");
    title.set_hexpand(true);
    body.append(&title);
    button.set_child(Some(&body));
    button
}

fn popover_menu_button(popover: &gtk::Popover, text: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(text);
    btn.add_css_class("popover-item");
    if let Some(child) = btn.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
        child.set_xalign(0.0);
    }
    let pop = popover.clone();
    btn.connect_clicked(move |_| pop.popdown());
    btn
}

fn build_ui(app: &adw::Application) {
    let loaded_settings = Settings::load();
    apply_theme(loaded_settings.theme);
    let initial_sidebar_width = loaded_settings.sidebar_width.clamp(170, 380);
    let initial_include_cli = loaded_settings.include_cli_packages;
    let settings = Rc::new(RefCell::new(loaded_settings));

    let css = gtk::CssProvider::new();
    css.load_from_string(STYLES);
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("PakScope · 包览")
        .default_width(1260)
        .default_height(780)
        .build();
    bind_dark_class(&window);

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let window_title = adw::WindowTitle::new("PakScope · 包览", "正在初始化…");
    header.set_title_widget(Some(&window_title));

    let all_toggle = gtk::ToggleButton::with_label("预览全部包");
    all_toggle.set_tooltip_text(Some("切换仅看桌面应用，或预览全部 APT / Snap / Flatpak / 本地软件"));
    all_toggle.set_active(initial_include_cli);
    header.pack_start(&all_toggle);

    let targeted_menu_btn = gtk::MenuButton::new();
    let menu_btn_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    menu_btn_box.append(&ui_common::image("find-location-symbolic", 16));
    menu_btn_box.append(&label("定点扫描", ""));
    targeted_menu_btn.set_child(Some(&menu_btn_box));
    targeted_menu_btn.set_tooltip_text(Some("只刷新指定来源或指定文件夹，保持低功耗"));

    let scan_popover = gtk::Popover::new();
    let pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    pop_box.add_css_class("popover-menu");
    let pop_inc = popover_menu_button(&scan_popover, "增量扫描（仅变动的来源）");
    let pop_apt = popover_menu_button(&scan_popover, "仅扫描 APT / DEB");
    let pop_snap = popover_menu_button(&scan_popover, "仅扫描 Snap");
    let pop_flatpak = popover_menu_button(&scan_popover, "仅扫描 Flatpak");
    let pop_appimage = popover_menu_button(&scan_popover, "仅扫描 AppImage");
    let pop_manual = popover_menu_button(&scan_popover, "仅扫描手动 / 本地");
    let pop_dir = popover_menu_button(&scan_popover, "选择文件夹定点扫描…");
    let pop_full = popover_menu_button(&scan_popover, "强制全量扫描（重建缓存）");
    let pop_clear = popover_menu_button(&scan_popover, "清除扫描缓存");
    for btn in [
        &pop_inc,
        &pop_apt,
        &pop_snap,
        &pop_flatpak,
        &pop_appimage,
        &pop_manual,
    ] {
        pop_box.append(btn);
    }
    pop_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    pop_box.append(&pop_dir);
    pop_box.append(&pop_full);
    pop_box.append(&pop_clear);
    scan_popover.set_child(Some(&pop_box));
    targeted_menu_btn.set_popover(Some(&scan_popover));
    header.pack_end(&targeted_menu_btn);

    let refresh = icon_button("view-refresh-symbolic", "增量刷新（低功耗）");
    header.pack_end(&refresh);
    toolbar.add_top_bar(&header);

    // Sidebar + Content Paned
    let side_pane = gtk::Paned::new(gtk::Orientation::Horizontal);
    side_pane.set_position(initial_sidebar_width);
    side_pane.set_shrink_start_child(false);
    side_pane.set_shrink_end_child(false);
    side_pane.set_wide_handle(true);

    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 4);
    sidebar.add_css_class("sidebar");
    sidebar.set_size_request(180, -1);

    let brand = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    brand.set_margin_bottom(8);
    brand.set_margin_start(6);
    brand.append(&ui_common::image("package-x-generic-symbolic", 30));
    let identity = gtk::Box::new(gtk::Orientation::Vertical, 2);
    identity.append(&label("PAKSCOPE", "brand-name"));
    identity.append(&label(&format!("包览 · v{CURRENT_VERSION}"), "muted"));
    brand.append(&identity);
    sidebar.append(&brand);

    sidebar.append(&label("软件视图", "sidebar-section-title"));
    let (btn_all, badge_all) = sidebar_filter_button("全部记录", "view-list-symbolic");
    btn_all.add_css_class("active");
    let (btn_desktop, badge_desktop) = sidebar_filter_button("桌面应用", "applications-other-symbolic");
    let (btn_cli, badge_cli) = sidebar_filter_button("CLI / 系统包", "utilities-terminal-symbolic");
    let (btn_dup, badge_dup) = sidebar_filter_button("多源重复", "edit-copy-symbolic");
    let (btn_broken, badge_broken) = sidebar_filter_button("损坏启动器", "dialog-warning-symbolic");
    let (btn_protected, badge_protected) = sidebar_filter_button("受保护核心", "security-high-symbolic");

    for btn in [
        &btn_all,
        &btn_desktop,
        &btn_cli,
        &btn_dup,
        &btn_broken,
        &btn_protected,
    ] {
        sidebar.append(btn);
    }

    sidebar.append(&label("工具与管理", "sidebar-section-title"));
    let export_btn = sidebar_action("导出清单", "document-save-symbolic");
    let diagnostics_btn = sidebar_action("扫描诊断", "dialog-information-symbolic");
    let history_btn = sidebar_action("操作历史", "document-open-recent-symbolic");
    let updater_btn = sidebar_action("检查更新", "software-update-available-symbolic");
    for btn in [&export_btn, &diagnostics_btn, &history_btn, &updater_btn] {
        sidebar.append(btn);
    }

    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_vexpand(true);
    sidebar.append(&spacer);

    let settings_btn = sidebar_action("设置", "emblem-system-symbolic");
    settings_btn.set_tooltip_text(Some("主题、全量扫描、缓存和 AppImage 目录"));
    sidebar.append(&settings_btn);
    side_pane.set_start_child(Some(&sidebar));

    // Content + Detail Paned
    let content_pane = gtk::Paned::new(gtk::Orientation::Horizontal);
    content_pane.set_position(760);
    content_pane.set_shrink_start_child(false);
    content_pane.set_shrink_end_child(true);
    content_pane.set_wide_handle(true);

    let main_col = gtk::Box::new(gtk::Orientation::Vertical, 12);
    main_col.add_css_class("main-column");
    main_col.set_size_request(380, -1);

    let heading_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    let view_heading = label("全部软件清单", "list-heading");
    heading_row.append(&view_heading);
    let count_lbl = label("…", "count-label");
    count_lbl.set_valign(gtk::Align::Baseline);
    heading_row.append(&count_lbl);
    let h_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    h_spacer.set_hexpand(true);
    heading_row.append(&h_spacer);
    let scan_badge = label("准备扫描", "scan-badge");
    heading_row.append(&scan_badge);
    main_col.append(&heading_row);

    let totals = label("", "stats-line");
    totals.set_wrap(true);
    main_col.append(&totals);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let search = gtk::SearchEntry::new();
    search.set_placeholder_text(Some("搜索名称、包名、路径、简介…"));
    search.set_hexpand(true);
    search.add_css_class("search-control");
    controls.append(&search);

    let source_dd = gtk::DropDown::from_strings(&[
        "全部来源",
        "APT / DEB",
        "Snap",
        "Flatpak",
        "AppImage",
        "手动 / 本地",
    ]);
    source_dd.add_css_class("source-filter");
    source_dd.set_tooltip_text(Some("按安装来源筛选"));
    controls.append(&source_dd);

    let sort_dd = gtk::DropDown::from_strings(&["名称 A–Z", "名称 Z–A", "体积从大到小", "按来源"]);
    sort_dd.add_css_class("sort-filter");
    sort_dd.set_tooltip_text(Some("排序方式"));
    controls.append(&sort_dd);
    main_col.append(&controls);

    // Virtualized ListView
    let data: Rc<RefCell<Vec<AppEntry>>> = Rc::new(RefCell::new(Vec::new()));
    let visible_items: Rc<RefCell<Vec<AppEntry>>> = Rc::new(RefCell::new(Vec::new()));
    let last_report: Rc<RefCell<Option<ScanReport>>> = Rc::new(RefCell::new(None));
    let view_filter = Rc::new(Cell::new(ViewFilter::All));

    let selection = gtk::SingleSelection::new(None::<gtk::gio::ListModel>);
    selection.set_autoselect(false);
    selection.set_can_unselect(true);

    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(|_, obj| {
        let Some(list_item) = obj.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 11);
        line.add_css_class("app-row-box");

        let tile = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tile.add_css_class("app-icon");
        let img = gtk::Image::new();
        img.set_pixel_size(28);
        tile.append(&img);
        line.append(&tile);

        let meta = gtk::Box::new(gtk::Orientation::Vertical, 3);
        meta.set_hexpand(true);
        let name_lbl = label("", "app-name");
        name_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let caption_lbl = label("", "app-caption");
        caption_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        meta.append(&name_lbl);
        meta.append(&caption_lbl);
        line.append(&meta);

        let flags_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        flags_box.set_valign(gtk::Align::Center);
        line.append(&flags_box);

        let source_lbl = label("", "source-chip");
        source_lbl.set_valign(gtk::Align::Center);
        line.append(&source_lbl);

        line.append(&ui_common::image("go-next-symbolic", 14));
        list_item.set_child(Some(&line));
    });

    {
        let visible_items = visible_items.clone();
        factory.connect_bind(move |_, obj| {
            let Some(list_item) = obj.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let pos = list_item.position() as usize;
            let items = visible_items.borrow();
            let Some(app) = items.get(pos) else {
                return;
            };
            let Some(line) = list_item.child().and_then(|c| c.downcast::<gtk::Box>().ok()) else {
                return;
            };
            let Some(tile) = line.first_child().and_then(|c| c.downcast::<gtk::Box>().ok()) else {
                return;
            };
            if let Some(img) = tile.first_child().and_then(|c| c.downcast::<gtk::Image>().ok()) {
                update_row_icon(&img, app);
            }
            let Some(meta) = tile.next_sibling().and_then(|c| c.downcast::<gtk::Box>().ok()) else {
                return;
            };
            if let Some(name_lbl) = meta.first_child().and_then(|c| c.downcast::<gtk::Label>().ok())
            {
                name_lbl.set_text(&app.name);
                if let Some(cap_lbl) = name_lbl
                    .next_sibling()
                    .and_then(|c| c.downcast::<gtk::Label>().ok())
                {
                    let size_part = app
                        .size_kib
                        .map(|k| format!("  ·  {}", format_size_kib(Some(k))))
                        .unwrap_or_default();
                    cap_lbl.set_text(&format!("{}  ·  {}{}", app.id, app.version, size_part));
                }
            }
            let Some(flags_box) = meta.next_sibling().and_then(|c| c.downcast::<gtk::Box>().ok())
            else {
                return;
            };
            clear(&flags_box);
            if app.is_cli {
                add_flag_chip(&flags_box, "CLI", "chip-cli");
            }
            if app.is_protected {
                add_flag_chip(&flags_box, "核心保护", "chip-protected");
            }
            if !app.duplicate_sources.is_empty() {
                add_flag_chip(&flags_box, "多源", "chip-duplicate");
            }
            if app.broken_launcher {
                add_flag_chip(&flags_box, "损坏", "chip-broken");
            }
            if let Some(source_lbl) = flags_box
                .next_sibling()
                .and_then(|c| c.downcast::<gtk::Label>().ok())
            {
                for k in ["apt", "snap", "flatpak", "appimage", "manual"] {
                    source_lbl.remove_css_class(&format!("source-{k}"));
                }
                source_lbl.set_text(app.source.label());
                source_lbl.add_css_class(&format!("source-{}", app.source.as_key()));
            }
        });
    }

    let list_view = gtk::ListView::new(Some(selection.clone()), Some(factory));
    list_view.add_css_class("inventory-list");
    list_view.set_single_click_activate(false);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list_view));
    main_col.append(&scroll);

    let empty_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
    empty_box.set_vexpand(true);
    empty_box.set_valign(gtk::Align::Center);
    empty_box.set_halign(gtk::Align::Center);
    let empty_lbl = label("当前筛选条件下没有匹配的软件", "empty-message");
    empty_box.append(&empty_lbl);
    empty_box.set_visible(false);
    main_col.append(&empty_box);

    content_pane.set_start_child(Some(&main_col));

    let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    panel.add_css_class("detail-panel");
    panel.set_size_request(280, -1);
    panel.set_visible(false);
    content_pane.set_end_child(Some(&panel));
    side_pane.set_end_child(Some(&content_pane));
    toolbar.set_content(Some(&side_pane));
    window.set_content(Some(&toolbar));

    let filter_widgets = FilterWidgets {
        selection: selection.clone(),
        scroll: scroll.clone(),
        empty_box: empty_box.clone(),
        visible_items: visible_items.clone(),
        count_lbl: count_lbl.clone(),
        panel: panel.clone(),
        view_filter: view_filter.clone(),
    };

    let apply_refill: Rc<dyn Fn()> = {
        let filter_widgets = filter_widgets.clone();
        let data = data.clone();
        let search = search.clone();
        let source_dd = source_dd.clone();
        let sort_dd = sort_dd.clone();
        Rc::new(move || {
            refill_list(
                &filter_widgets,
                &data.borrow(),
                &search.text(),
                source_dd.selected(),
                sort_dd.selected(),
            );
        })
    };

    let update_badges = {
        let badge_all = badge_all.clone();
        let badge_desktop = badge_desktop.clone();
        let badge_cli = badge_cli.clone();
        let badge_dup = badge_dup.clone();
        let badge_broken = badge_broken.clone();
        let badge_protected = badge_protected.clone();
        Rc::new(move |apps: &[AppEntry]| {
            let total = apps.len();
            let cli = apps.iter().filter(|a| a.is_cli).count();
            let desktop = total.saturating_sub(cli);
            let dup = apps.iter().filter(|a| !a.duplicate_sources.is_empty()).count();
            let broken = apps.iter().filter(|a| a.broken_launcher).count();
            let prot = apps.iter().filter(|a| a.is_protected).count();
            badge_all.set_text(&total.to_string());
            badge_desktop.set_text(&desktop.to_string());
            badge_cli.set_text(&cli.to_string());
            badge_dup.set_text(&dup.to_string());
            badge_broken.set_text(&broken.to_string());
            badge_protected.set_text(&prot.to_string());
        })
    };

    // Scan runner shared across startup, refresh, targeted scan, settings changes, and post-uninstall
    let scan_generation = Rc::new(Cell::new(0u64));
    let run_scan: Rc<dyn Fn(ScanRequest)> = {
        let data = data.clone();
        let last_report = last_report.clone();
        let settings = settings.clone();
        let refresh = refresh.clone();
        let targeted_menu_btn = targeted_menu_btn.clone();
        let scan_badge = scan_badge.clone();
        let window_title = window_title.clone();
        let totals = totals.clone();
        let apply_refill = apply_refill.clone();
        let update_badges = update_badges.clone();
        let window = window.clone();
        let scan_generation = scan_generation.clone();
        Rc::new(move |req: ScanRequest| {
            let gen = scan_generation.get().wrapping_add(1);
            scan_generation.set(gen);
            refresh.set_sensitive(false);
            targeted_menu_btn.set_sensitive(false);
            scan_badge.set_text("扫描中…");
            window_title.set_subtitle("正在低功耗检索软件状态…");

            let opts = ScanOptions::from_settings(&settings.borrow());
            let refresh = refresh.clone();
            let targeted_menu_btn = targeted_menu_btn.clone();
            let scan_badge = scan_badge.clone();
            let window_title = window_title.clone();
            let totals = totals.clone();
            let data = data.clone();
            let last_report = last_report.clone();
            let apply_refill = apply_refill.clone();
            let update_badges = update_badges.clone();
            let window = window.clone();
            let scan_generation = scan_generation.clone();

            spawn_bg(
                move || -> Result<ScanReport, String> {
                    match req {
                        ScanRequest::Incremental => Ok(scan_incremental(&opts)),
                        ScanRequest::Full => Ok(scan_full_and_cache(&opts)),
                        ScanRequest::Source(src) => Ok(scan_source_targeted(src, &opts)),
                        ScanRequest::Directory(dir) => scan_directory_targeted(&dir, &opts),
                    }
                },
                move |res| {
                    if scan_generation.get() != gen {
                        return;
                    }
                    refresh.set_sensitive(true);
                    targeted_menu_btn.set_sensitive(true);
                    match res {
                        Some(Ok(report)) => {
                            let mode_text = format_scan_mode(&report.mode, &report.refreshed_sources);
                            let subtitle = format!(
                                "{mode_text} · {} 项 · {} ms",
                                report.apps.len(),
                                report.elapsed_ms
                            );
                            scan_badge.set_text(&format!("{mode_text} · {} ms", report.elapsed_ms));
                            window_title.set_subtitle(&subtitle);
                            totals.set_text(&summary_line(&report.apps));
                            update_badges(&report.apps);
                            *data.borrow_mut() = report.apps.clone();
                            *last_report.borrow_mut() = Some(report);
                            apply_refill();
                        }
                        Some(Err(err)) => {
                            scan_badge.set_text("扫描失败");
                            window_title.set_subtitle("扫描未完成");
                            message(&window, "扫描失败", &err);
                        }
                        None => {
                            scan_badge.set_text("扫描中断");
                            window_title.set_subtitle("后台任务意外中断");
                        }
                    }
                },
            );
        })
    };

    let on_removed: Rc<dyn Fn(Source)> = {
        let run_scan = run_scan.clone();
        Rc::new(move |src| {
            run_scan(ScanRequest::Source(src));
        })
    };

    // Row selection & activation -> open details
    {
        let window = window.clone();
        let panel = panel.clone();
        let content_pane = content_pane.clone();
        let visible_items = visible_items.clone();
        let settings = settings.clone();
        let on_removed = on_removed.clone();
        selection.connect_selected_notify(move |sel| {
            let idx = sel.selected();
            if idx == gtk::INVALID_LIST_POSITION {
                return;
            }
            if let Some(app) = visible_items.borrow().get(idx as usize) {
                show_details(&window, &panel, &content_pane, sel, app, &settings, &on_removed);
            }
        });
    }
    {
        let window = window.clone();
        let panel = panel.clone();
        let content_pane = content_pane.clone();
        let selection = selection.clone();
        let visible_items = visible_items.clone();
        let settings = settings.clone();
        let on_removed = on_removed.clone();
        list_view.connect_activate(move |_, pos| {
            if let Some(app) = visible_items.borrow().get(pos as usize) {
                show_details(
                    &window,
                    &panel,
                    &content_pane,
                    &selection,
                    app,
                    &settings,
                    &on_removed,
                );
            }
        });
    }

    // Debounced search (one-shot 120ms timer; zero idle polling)
    let search_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
    {
        let apply_refill = apply_refill.clone();
        let search_timer = search_timer.clone();
        search.connect_search_changed(move |_| {
            if let Some(id) = search_timer.borrow_mut().take() {
                id.remove();
            }
            let apply_refill = apply_refill.clone();
            let search_timer_inner = search_timer.clone();
            let id = glib::timeout_add_local_once(Duration::from_millis(120), move || {
                *search_timer_inner.borrow_mut() = None;
                apply_refill();
            });
            *search_timer.borrow_mut() = Some(id);
        });
    }

    {
        let apply_refill = apply_refill.clone();
        source_dd.connect_selected_notify(move |_| apply_refill());
    }
    {
        let apply_refill = apply_refill.clone();
        sort_dd.connect_selected_notify(move |_| apply_refill());
    }

    // Sidebar view filter switches
    let filter_buttons = [
        (btn_all.clone(), ViewFilter::All, "全部软件清单"),
        (btn_desktop.clone(), ViewFilter::Desktop, "桌面应用"),
        (btn_cli.clone(), ViewFilter::CliAndSystem, "CLI 与系统包"),
        (btn_dup.clone(), ViewFilter::Duplicates, "多来源重复软件"),
        (btn_broken.clone(), ViewFilter::Broken, "损坏的启动器"),
        (btn_protected.clone(), ViewFilter::Protected, "受保护核心包"),
    ];
    for (btn, mode, title_text) in &filter_buttons {
        let all_btns: Vec<gtk::Button> = filter_buttons.iter().map(|(b, _, _)| b.clone()).collect();
        let view_filter = view_filter.clone();
        let apply_refill = apply_refill.clone();
        let view_heading = view_heading.clone();
        let mode = *mode;
        let title_text = *title_text;
        btn.connect_clicked(move |clicked| {
            for b in &all_btns {
                b.remove_css_class("active");
            }
            clicked.add_css_class("active");
            view_filter.set(mode);
            view_heading.set_text(title_text);
            apply_refill();
        });
    }

    // Header "预览全部包" ToggleButton synced with Settings
    let syncing_toggle = Rc::new(Cell::new(false));
    {
        let settings = settings.clone();
        let run_scan = run_scan.clone();
        let syncing_toggle = syncing_toggle.clone();
        let window = window.clone();
        all_toggle.connect_toggled(move |btn| {
            if syncing_toggle.get() {
                return;
            }
            {
                let mut s = settings.borrow_mut();
                s.include_cli_packages = btn.is_active();
                if let Err(err) = s.save() {
                    message(&window, "保存设置失败", &err);
                }
            }
            run_scan(ScanRequest::Incremental);
        });
    }

    // Header refresh & targeted scan popover actions
    {
        let run_scan = run_scan.clone();
        refresh.connect_clicked(move |_| run_scan(ScanRequest::Incremental));
    }
    {
        let run_scan = run_scan.clone();
        pop_inc.connect_clicked(move |_| run_scan(ScanRequest::Incremental));
    }
    for (btn, src) in [
        (pop_apt, Source::Apt),
        (pop_snap, Source::Snap),
        (pop_flatpak, Source::Flatpak),
        (pop_appimage, Source::AppImage),
        (pop_manual, Source::Manual),
    ] {
        let run_scan = run_scan.clone();
        btn.connect_clicked(move |_| run_scan(ScanRequest::Source(src)));
    }
    {
        let run_scan = run_scan.clone();
        pop_full.connect_clicked(move |_| run_scan(ScanRequest::Full));
    }
    {
        let window = window.clone();
        let run_scan = run_scan.clone();
        pop_dir.connect_clicked(move |_| {
            let chooser = gtk::FileDialog::new();
            chooser.set_title("选择要定点扫描的文件夹");
            let run_scan = run_scan.clone();
            chooser.select_folder(
                Some(&window),
                None::<&gtk::gio::Cancellable>,
                move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            run_scan(ScanRequest::Directory(path));
                        }
                    }
                },
            );
        });
    }
    {
        let window = window.clone();
        let run_scan = run_scan.clone();
        pop_clear.connect_clicked(move |_| match clear_scan_cache() {
            Ok(()) => run_scan(ScanRequest::Full),
            Err(err) => message(&window, "清除缓存失败", &err),
        });
    }

    // Sidebar tools
    {
        let window = window.clone();
        let data = data.clone();
        export_btn.connect_clicked(move |_| show_export_dialog(&window, &data));
    }
    {
        let window = window.clone();
        let data = data.clone();
        let last_report = last_report.clone();
        let settings = settings.clone();
        diagnostics_btn.connect_clicked(move |_| {
            show_diagnostics(&window, &data, &last_report, &settings);
        });
    }
    {
        let window = window.clone();
        history_btn.connect_clicked(move |_| history_ui::open(&window));
    }
    {
        let window = window.clone();
        updater_btn.connect_clicked(move |_| updater_ui::open(&window));
    }
    {
        let window = window.clone();
        let settings = settings.clone();
        let side_pane = side_pane.clone();
        let run_scan = run_scan.clone();
        let all_toggle = all_toggle.clone();
        let syncing_toggle = syncing_toggle.clone();
        let on_scan_changed: Rc<dyn Fn()> = {
            let settings = settings.clone();
            let run_scan = run_scan.clone();
            let all_toggle = all_toggle.clone();
            let syncing_toggle = syncing_toggle.clone();
            Rc::new(move || {
                syncing_toggle.set(true);
                all_toggle.set_active(settings.borrow().include_cli_packages);
                syncing_toggle.set(false);
                run_scan(ScanRequest::Incremental);
            })
        };
        settings_btn.connect_clicked(move |_| {
            settings_ui::open(&window, settings.clone(), &side_pane, on_scan_changed.clone());
        });
    }

    // Persist sidebar width cleanly on close
    {
        let settings = settings.clone();
        let side_pane = side_pane.clone();
        window.connect_close_request(move |_| {
            let pos = side_pane.position().clamp(170, 380);
            let mut s = settings.borrow_mut();
            if s.sidebar_width != pos {
                s.sidebar_width = pos;
                let _ = s.save();
            }
            glib::Propagation::Proceed
        });
    }

    window.present();
    run_scan(ScanRequest::Incremental);
}

fn main() {
    let app = adw::Application::builder()
        .application_id("io.github.lbg2002.PakScope")
        .build();
    app.connect_activate(build_ui);
    app.run();
}
