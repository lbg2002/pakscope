//! GitHub Release update checker and SHA-256 verified DEB installer UI.
use crate::ui_common::{bind_dark_class, label, spawn_bg};
use adw::gtk;
use adw::prelude::*;
use gtk::glib;
use pakscope::history::record_event;
use pakscope::updater::{
    check_for_updates, download_and_verify_update, install_downloaded_update, DownloadedUpdate,
    UpdateCheckResult, CURRENT_VERSION,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

pub fn open(parent: &adw::ApplicationWindow) {
    let dialog = gtk::Window::builder()
        .title("软件更新")
        .transient_for(parent)
        .modal(true)
        .default_width(460)
        .default_height(340)
        .build();
    bind_dark_class(&dialog);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    layout.set_margin_top(18);
    layout.set_margin_bottom(18);

    let status_lbl = label("正在检查更新…", "title-3");
    status_lbl.set_wrap(true);
    layout.append(&status_lbl);

    let notes_view = gtk::TextView::new();
    notes_view.set_editable(false);
    notes_view.set_cursor_visible(false);
    notes_view.set_wrap_mode(gtk::WrapMode::WordChar);
    notes_view.set_left_margin(10);
    notes_view.set_right_margin(10);
    notes_view.set_top_margin(8);
    notes_view.set_bottom_margin(8);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&notes_view));
    layout.append(&scroll);

    let progress_lbl = label("", "muted");
    progress_lbl.set_wrap(true);
    progress_lbl.set_selectable(true);
    layout.append(&progress_lbl);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);

    let close_btn = gtk::Button::with_label("关闭");
    let install_btn = gtk::Button::with_label("立即更新");
    install_btn.add_css_class("suggested-action");
    install_btn.set_visible(false);
    actions.append(&close_btn);
    actions.append(&install_btn);
    layout.append(&actions);

    let latest_release = Rc::new(RefCell::new(None));
    let weak_dialog = dialog.downgrade();
    close_btn.connect_clicked(move |_| {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.close();
        }
    });

    {
        let latest_release = latest_release.clone();
        let progress_lbl = progress_lbl.clone();
        let weak_dialog = dialog.downgrade();
        let close_btn = close_btn.clone();
        install_btn.connect_clicked(move |btn| {
            let Some(dialog) = weak_dialog.upgrade() else {
                return;
            };
            let Some(rel) = latest_release.borrow().clone() else {
                return;
            };
            btn.set_sensitive(false);
            close_btn.set_sensitive(false);
            dialog.set_deletable(false);
            progress_lbl.set_text("正在下载更新…");
            let (tx, rx) =
                mpsc::channel::<Result<Result<(DownloadedUpdate, String), String>, String>>();
            std::thread::spawn(move || {
                let outcome = download_and_verify_update(&rel, |msg| {
                    let _ = tx.send(Err(msg.to_string()));
                })
                .and_then(|pkg| {
                    let _ = tx.send(Err("正在安装，请在系统提示时授权…".into()));
                    install_downloaded_update(&pkg).map(|msg| (pkg, msg))
                });
                let _ = tx.send(Ok(outcome));
            });

            let progress_lbl = progress_lbl.clone();
            let install_btn = btn.clone();
            let close_btn = close_btn.clone();
            glib::timeout_add_local(Duration::from_millis(90), move || {
                let result = match rx.try_recv() {
                    Ok(Err(msg)) => {
                        progress_lbl.set_text(&msg);
                        return glib::ControlFlow::Continue;
                    }
                    Ok(Ok(result)) => result,
                    Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                    Err(mpsc::TryRecvError::Disconnected) => Err("更新任务中断".to_string()),
                };
                dialog.set_deletable(true);
                close_btn.set_sensitive(true);
                match result {
                    Ok((pkg, msg)) => {
                        record_event(
                            "应用内更新",
                            "PakScope",
                            "pakscope",
                            "GitHub Release",
                            &pkg.install_command_preview,
                            true,
                            &msg,
                        );
                        install_btn.set_visible(false);
                        close_btn.set_label("完成");
                        progress_lbl.set_text("安装完成，重新打开 PakScope 即可使用新版本。");
                    }
                    Err(err) => {
                        record_event(
                            "应用内更新",
                            "PakScope",
                            "pakscope",
                            "GitHub Release",
                            "pkexec apt-get install",
                            false,
                            &err,
                        );
                        progress_lbl.set_text(&err);
                        install_btn.set_label("重试");
                        install_btn.set_sensitive(true);
                    }
                }
                glib::ControlFlow::Break
            });
        });
    }

    scroll.set_visible(false);
    spawn_bg(check_for_updates, move |res| match res {
        Some(Ok(UpdateCheckResult::UpdateAvailable(rel))) => {
            status_lbl.set_text(&format!(
                "PakScope {} · 当前 v{CURRENT_VERSION}",
                rel.tag_name
            ));
            notes_view.buffer().set_text(if rel.body.trim().is_empty() {
                "此版本未提供更新说明。"
            } else {
                rel.body.trim()
            });
            scroll.set_visible(true);
            if rel.deb_asset.is_some() && rel.sha256_asset.is_some() {
                close_btn.set_label("稍后");
                install_btn.set_visible(true);
                *latest_release.borrow_mut() = Some(rel);
            } else {
                progress_lbl.set_text("此版本暂未提供适用的安装包或校验文件。");
            }
        }
        Some(Ok(UpdateCheckResult::UpToDate { .. })) => {
            status_lbl.set_text(&format!("PakScope v{CURRENT_VERSION} 已是最新版本"));
        }
        Some(Ok(UpdateCheckResult::NoReleasesYet { .. })) => {
            status_lbl.set_text("暂未发布正式版本")
        }
        Some(Err(err)) => {
            status_lbl.set_text("检查更新失败");
            progress_lbl.set_text(&err);
        }
        None => status_lbl.set_text("检查更新任务中断"),
    });

    dialog.set_child(Some(&layout));
    dialog.present();
}
