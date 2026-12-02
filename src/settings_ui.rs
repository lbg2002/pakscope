//! Persistent settings dialog for PakScope (theme, scanning scope, cache, custom AppImage dirs).
use crate::ui_common::{apply_theme, bind_dark_class, clear, label, message};
use adw::gtk;
use adw::prelude::*;
use pakscope::scanner::{cache_path, clear_scan_cache};
use pakscope::settings::{Settings, ThemeMode};
use pakscope::updater::CURRENT_VERSION;
use std::cell::RefCell;
use std::rc::Rc;

fn save_with_feedback(parent: &gtk::Window, settings: &Settings) {
    if let Err(err) = settings.save() {
        message(parent, "保存设置失败", &err);
    }
}

pub fn open(
    parent: &adw::ApplicationWindow,
    settings: Rc<RefCell<Settings>>,
    side_pane: &gtk::Paned,
    on_scan_settings_changed: Rc<dyn Fn()>,
) {
    let dialog = gtk::Window::builder()
        .title("PakScope · 设置")
        .transient_for(parent)
        .modal(true)
        .default_width(520)
        .default_height(580)
        .build();
    bind_dark_class(&dialog);

    let scroll = gtk::ScrolledWindow::new();
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 14);
    layout.set_margin_start(22);
    layout.set_margin_end(22);
    layout.set_margin_top(18);
    layout.set_margin_bottom(22);

    // 1. Theme
    layout.append(&label("外观与主题", "panel-title"));
    let theme_card = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    theme_card.add_css_class("settings-card");
    let theme_lbl = label("界面颜色模式", "info-value");
    theme_lbl.set_hexpand(true);
    theme_card.append(&theme_lbl);

    let theme_dd = gtk::DropDown::from_strings(&["跟随系统", "浅色", "深色"]);
    theme_dd.set_selected(match settings.borrow().theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    });
    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        theme_dd.connect_selected_notify(move |dd| {
            let mode = match dd.selected() {
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            apply_theme(mode);
            let mut s = settings.borrow_mut();
            s.theme = mode;
            save_with_feedback(&dialog_win, &s);
        });
    }
    theme_card.append(&theme_dd);
    layout.append(&theme_card);

    // 2. Scanning & Low-Power Cache
    layout.append(&label("扫描范围与低功耗缓存", "panel-title"));
    let scan_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    scan_card.add_css_class("settings-card");

    let cli_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let cli_texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    cli_texts.set_hexpand(true);
    cli_texts.append(&label("预览全部软件包（含 CLI、系统包与局部目录）", "app-name"));
    cli_texts.append(&label(
        "开启后记录全部 APT/Snap/Flatpak/Runtime 及 /opt、~/.local/bin 软件",
        "muted",
    ));
    let cli_switch = gtk::Switch::new();
    cli_switch.set_valign(gtk::Align::Center);
    cli_switch.set_active(settings.borrow().include_cli_packages);
    cli_row.append(&cli_texts);
    cli_row.append(&cli_switch);
    scan_card.append(&cli_row);

    let dl_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let dl_texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    dl_texts.set_hexpand(true);
    dl_texts.append(&label("扫描下载目录中的 AppImage", "app-name"));
    dl_texts.append(&label("检查 ~/Downloads 与 ~/下载 目录顶层的 .AppImage 文件", "muted"));
    let dl_switch = gtk::Switch::new();
    dl_switch.set_valign(gtk::Align::Center);
    dl_switch.set_active(settings.borrow().scan_downloads_appimage);
    dl_row.append(&dl_texts);
    dl_row.append(&dl_switch);
    scan_card.append(&dl_row);

    let cache_row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let cache_texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    cache_texts.set_hexpand(true);
    cache_texts.append(&label("启用低功耗持久化增量缓存", "app-name"));
    cache_texts.append(&label(
        "仅对元数据指纹发生变化的来源重新调用包管理器，未变化来源直接复用缓存",
        "muted",
    ));
    let cache_switch = gtk::Switch::new();
    cache_switch.set_valign(gtk::Align::Center);
    cache_switch.set_active(settings.borrow().incremental_cache);
    cache_row.append(&cache_texts);
    cache_row.append(&cache_switch);
    scan_card.append(&cache_row);

    let cache_path_str = cache_path()
        .map(|p| format!("缓存文件：{}", p.display()))
        .unwrap_or_else(|| "缓存路径未定位".into());
    let cache_path_lbl = label(&cache_path_str, "muted");
    cache_path_lbl.set_wrap(true);
    cache_path_lbl.set_selectable(true);
    scan_card.append(&cache_path_lbl);

    let clear_cache_btn = gtk::Button::with_label("立即清除扫描缓存");
    clear_cache_btn.set_halign(gtk::Align::Start);
    {
        let dialog_win = dialog.clone();
        let on_changed = on_scan_settings_changed.clone();
        clear_cache_btn.connect_clicked(move |_| match clear_scan_cache() {
            Ok(()) => {
                message(&dialog_win, "缓存已清除", "下次扫描将重新构建软件快照缓存。");
                on_changed();
            }
            Err(err) => message(&dialog_win, "清除缓存失败", &err),
        });
    }
    scan_card.append(&clear_cache_btn);
    layout.append(&scan_card);

    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        let on_changed = on_scan_settings_changed.clone();
        cli_switch.connect_state_set(move |_, active| {
            {
                let mut s = settings.borrow_mut();
                s.include_cli_packages = active;
                save_with_feedback(&dialog_win, &s);
            }
            on_changed();
            gtk::glib::Propagation::Proceed
        });
    }
    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        let on_changed = on_scan_settings_changed.clone();
        dl_switch.connect_state_set(move |_, active| {
            {
                let mut s = settings.borrow_mut();
                s.scan_downloads_appimage = active;
                save_with_feedback(&dialog_win, &s);
            }
            on_changed();
            gtk::glib::Propagation::Proceed
        });
    }
    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        cache_switch.connect_state_set(move |_, active| {
            let mut s = settings.borrow_mut();
            s.incremental_cache = active;
            save_with_feedback(&dialog_win, &s);
            gtk::glib::Propagation::Proceed
        });
    }

    // 3. Custom AppImage directories
    layout.append(&label("自定义 AppImage 扫描与托管目录", "panel-title"));
    let dirs_card = gtk::Box::new(gtk::Orientation::Vertical, 10);
    dirs_card.add_css_class("settings-card");
    let dirs_list = gtk::Box::new(gtk::Orientation::Vertical, 6);

    let rebuild_dirs: Rc<dyn Fn()> = {
        let dirs_list = dirs_list.clone();
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        let on_changed = on_scan_settings_changed.clone();
        let holder: Rc<RefCell<Option<Rc<dyn Fn()>>>> = Rc::new(RefCell::new(None));
        let holder_weak = Rc::downgrade(&holder);
        let f: Rc<dyn Fn()> = Rc::new(move || {
            clear(&dirs_list);
            let dirs = settings.borrow().custom_appimage_dirs.clone();
            if dirs.is_empty() {
                dirs_list.append(&label("尚未添加自定义目录（默认已扫描 ~/Applications 等）", "muted"));
                return;
            }
            for dir in dirs {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let path_lbl = label(&dir, "info-value");
                path_lbl.set_hexpand(true);
                path_lbl.set_wrap(true);
                path_lbl.set_selectable(true);
                let rm_btn = gtk::Button::with_label("移除");
                rm_btn.add_css_class("flat");
                let settings = settings.clone();
                let dialog_win = dialog_win.clone();
                let on_changed = on_changed.clone();
                let holder_weak = holder_weak.clone();
                let target = dir.clone();
                rm_btn.connect_clicked(move |_| {
                    {
                        let mut s = settings.borrow_mut();
                        s.remove_appimage_dir(&target);
                        save_with_feedback(&dialog_win, &s);
                    }
                    if let Some(h) = holder_weak.upgrade() {
                        if let Some(cb) = h.borrow().as_ref() {
                            cb();
                        }
                    }
                    on_changed();
                });
                row.append(&path_lbl);
                row.append(&rm_btn);
                dirs_list.append(&row);
            }
        });
        *holder.borrow_mut() = Some(f.clone());
        f
    };
    rebuild_dirs();
    dirs_card.append(&dirs_list);

    let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let dir_entry = gtk::Entry::new();
    dir_entry.set_placeholder_text(Some("输入目录路径（支持 ~/ 开头的路径）"));
    dir_entry.set_hexpand(true);
    let add_btn = gtk::Button::with_label("添加");
    let browse_btn = gtk::Button::with_label("浏览…");
    add_row.append(&dir_entry);
    add_row.append(&add_btn);
    add_row.append(&browse_btn);
    dirs_card.append(&add_row);
    layout.append(&dirs_card);

    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        let dir_entry = dir_entry.clone();
        let rebuild_dirs = rebuild_dirs.clone();
        let on_changed = on_scan_settings_changed.clone();
        add_btn.connect_clicked(move |_| {
            let text = dir_entry.text().to_string();
            let res = {
                let mut s = settings.borrow_mut();
                let out = s.add_appimage_dir(&text);
                if out.is_ok() {
                    save_with_feedback(&dialog_win, &s);
                }
                out
            };
            match res {
                Ok(_) => {
                    dir_entry.set_text("");
                    rebuild_dirs();
                    on_changed();
                }
                Err(err) => message(&dialog_win, "无法添加目录", &err),
            }
        });
    }
    {
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        let rebuild_dirs = rebuild_dirs.clone();
        let on_changed = on_scan_settings_changed.clone();
        browse_btn.connect_clicked(move |_| {
            let chooser = gtk::FileDialog::new();
            chooser.set_title("选择 AppImage 扫描目录");
            let settings = settings.clone();
            let dialog_win_inner = dialog_win.clone();
            let rebuild_dirs = rebuild_dirs.clone();
            let on_changed = on_changed.clone();
            chooser.select_folder(
                Some(&dialog_win),
                None::<&gtk::gio::Cancellable>,
                move |res| {
                    if let Ok(file) = res {
                        if let Some(path) = file.path() {
                            let added = {
                                let mut s = settings.borrow_mut();
                                let out = s.add_appimage_dir(&path.to_string_lossy());
                                if out.is_ok() {
                                    save_with_feedback(&dialog_win_inner, &s);
                                }
                                out
                            };
                            match added {
                                Ok(_) => {
                                    rebuild_dirs();
                                    on_changed();
                                }
                                Err(err) => message(&dialog_win_inner, "无法添加目录", &err),
                            }
                        }
                    }
                },
            );
        });
    }

    // 4. Layout & About
    layout.append(&label("布局与关于", "panel-title"));
    let footer_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let reset_btn = gtk::Button::with_label("恢复默认侧栏宽度");
    {
        let side_pane = side_pane.clone();
        let settings = settings.clone();
        let dialog_win = dialog.clone();
        reset_btn.connect_clicked(move |_| {
            side_pane.set_position(224);
            let mut s = settings.borrow_mut();
            s.sidebar_width = 224;
            save_with_feedback(&dialog_win, &s);
        });
    }
    footer_row.append(&reset_btn);

    let about_btn = gtk::Button::with_label(&format!("关于 PakScope {CURRENT_VERSION}"));
    {
        let dialog_win = dialog.clone();
        about_btn.connect_clicked(move |_| {
            message(
                &dialog_win,
                &format!("PakScope · 包览 v{CURRENT_VERSION}"),
                "原生、低功耗 Linux 软件资产管理器。\n支持全源软件盘点、基于缓存指纹的增量/定点扫描、全源安装文件预览、安全卸载模拟拦截与 GitHub Release 更新。",
            );
        });
    }
    footer_row.append(&about_btn);

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    footer_row.append(&spacer);

    let close_btn = gtk::Button::with_label("关闭");
    {
        let dialog_win = dialog.clone();
        close_btn.connect_clicked(move |_| dialog_win.close());
    }
    footer_row.append(&close_btn);
    layout.append(&footer_row);

    scroll.set_child(Some(&layout));
    dialog.set_child(Some(&scroll));
    dialog.present();
}
