//! GitHub Release update checker and SHA-256 verified DEB installer UI.
use crate::ui_common::{bind_dark_class, label, spawn_bg};
use adw::gtk;
use adw::prelude::*;
use gtk::glib;
use pakscope::history::record_event;
use pakscope::updater::{
    check_for_updates, download_and_verify_update, install_downloaded_update,
    save_deb_to_downloads, DownloadedUpdate, ReleaseInfo, UpdateCheckResult, CURRENT_VERSION,
    RELEASES_PAGE_URL,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

fn open_url(url: &str) {
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

pub fn open(parent: &adw::ApplicationWindow) {
    let dialog = gtk::Window::builder()
        .title("PakScope · 检查更新")
        .transient_for(parent)
        .modal(true)
        .default_width(580)
        .default_height(480)
        .build();
    bind_dark_class(&dialog);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    layout.set_margin_top(18);
    layout.set_margin_bottom(18);

    layout.append(&label(
        &format!("当前运行版本：PakScope v{CURRENT_VERSION}"),
        "title-3",
    ));
    layout.append(&label(
        "仅在你点击检查或安装时访问 GitHub Release（HTTPS 域名白名单 + SHA-256 校验）。",
        "muted",
    ));

    let status_lbl = label("正在连接 GitHub 检查最新版本…", "banner-box");
    status_lbl.add_css_class("banner-info");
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

    let recheck_btn = gtk::Button::with_label("重新检查");
    let open_page_btn = gtk::Button::with_label("打开发布页");
    let save_deb_btn = gtk::Button::with_label("下载 .deb 到下载目录");
    save_deb_btn.set_visible(false);
    let install_btn = gtk::Button::with_label("下载并安装更新");
    install_btn.add_css_class("suggested-action");
    install_btn.set_visible(false);
    let close_btn = gtk::Button::with_label("关闭");

    actions.append(&recheck_btn);
    actions.append(&open_page_btn);
    actions.append(&save_deb_btn);
    actions.append(&install_btn);
    actions.append(&close_btn);
    layout.append(&actions);

    let latest_release: Rc<RefCell<Option<ReleaseInfo>>> = Rc::new(RefCell::new(None));
    let downloaded_pkg: Rc<RefCell<Option<DownloadedUpdate>>> = Rc::new(RefCell::new(None));
    let page_url: Rc<RefCell<String>> = Rc::new(RefCell::new(RELEASES_PAGE_URL.to_string()));

    let run_check: Rc<dyn Fn()> = {
        let status_lbl = status_lbl.clone();
        let notes_view = notes_view.clone();
        let progress_lbl = progress_lbl.clone();
        let recheck_btn = recheck_btn.clone();
        let save_deb_btn = save_deb_btn.clone();
        let install_btn = install_btn.clone();
        let latest_release = latest_release.clone();
        let downloaded_pkg = downloaded_pkg.clone();
        let page_url = page_url.clone();
        Rc::new(move || {
            recheck_btn.set_sensitive(false);
            save_deb_btn.set_visible(false);
            install_btn.set_visible(false);
            *latest_release.borrow_mut() = None;
            *downloaded_pkg.borrow_mut() = None;
            status_lbl.set_text("正在连接 GitHub 检查最新版本…");
            notes_view.buffer().set_text("");
            progress_lbl.set_text("");

            let status_lbl = status_lbl.clone();
            let notes_view = notes_view.clone();
            let recheck_btn = recheck_btn.clone();
            let save_deb_btn = save_deb_btn.clone();
            let install_btn = install_btn.clone();
            let latest_release = latest_release.clone();
            let page_url = page_url.clone();

            spawn_bg(check_for_updates, move |res| {
                recheck_btn.set_sensitive(true);
                match res {
                    Some(Ok(UpdateCheckResult::UpdateAvailable(rel))) => {
                        *page_url.borrow_mut() = rel.html_url.clone();
                        status_lbl.set_text(&format!(
                            "发现新版本：{}（当前 v{CURRENT_VERSION}）",
                            rel.tag_name
                        ));
                        let asset_desc = rel
                            .deb_asset
                            .as_ref()
                            .map(|a| format!("安装包：{} ({:.2} MiB)", a.name, a.size_bytes as f64 / (1024.0 * 1024.0)))
                            .unwrap_or_else(|| "未检测到当前架构的 .deb 资产，可打开 Release 页面手动下载。".into());
                        let sha_desc = if rel.sha256_asset.is_some() {
                            "附带 SHA256SUMS 校验文件"
                        } else {
                            "未附带 SHA256SUMS，将执行 DEB 包结构校验"
                        };
                        notes_view.buffer().set_text(&format!(
                            "{}\n{}\n发布时间：{}\n\n{}",
                            asset_desc,
                            sha_desc,
                            if rel.published_at.is_empty() {
                                "未知"
                            } else {
                                &rel.published_at
                            },
                            if rel.body.trim().is_empty() {
                                "（无更新说明）"
                            } else {
                                rel.body.trim()
                            }
                        ));
                        let has_deb = rel.deb_asset.is_some();
                        save_deb_btn.set_visible(has_deb);
                        install_btn.set_visible(has_deb);
                        *latest_release.borrow_mut() = Some(rel);
                    }
                    Some(Ok(UpdateCheckResult::UpToDate {
                        current_version,
                        latest,
                    })) => {
                        *page_url.borrow_mut() = latest.html_url.clone();
                        status_lbl.set_text(&format!(
                            "当前已是最新版本：v{current_version}（GitHub 最新 {}）",
                            latest.tag_name
                        ));
                        notes_view.buffer().set_text(if latest.body.trim().is_empty() {
                            "当前已是最新版本。"
                        } else {
                            latest.body.trim()
                        });
                    }
                    Some(Ok(UpdateCheckResult::NoReleasesYet {
                        current_version,
                        releases_url,
                    })) => {
                        *page_url.borrow_mut() = releases_url.clone();
                        status_lbl.set_text(&format!(
                            "当前运行 v{current_version}，仓库尚未发布正式 Release。"
                        ));
                        notes_view.buffer().set_text(&format!("发布页地址：{releases_url}"));
                    }
                    Some(Err(err)) => {
                        status_lbl.set_text("检查更新失败");
                        notes_view.buffer().set_text(&err);
                    }
                    None => {
                        status_lbl.set_text("检查更新任务中断");
                    }
                }
            });
        })
    };

    {
        let run_check = run_check.clone();
        recheck_btn.connect_clicked(move |_| run_check());
    }
    {
        let page_url = page_url.clone();
        open_page_btn.connect_clicked(move |_| open_url(&page_url.borrow()));
    }
    {
        let dialog = dialog.clone();
        close_btn.connect_clicked(move |_| dialog.close());
    }

    // Download only
    {
        let latest_release = latest_release.clone();
        let downloaded_pkg = downloaded_pkg.clone();
        let progress_lbl = progress_lbl.clone();
        let save_deb_btn_handle = save_deb_btn.clone();
        let install_btn_handle = install_btn.clone();
        save_deb_btn.connect_clicked(move |btn| {
            let Some(rel) = latest_release.borrow().clone() else {
                return;
            };
            btn.set_sensitive(false);
            install_btn_handle.set_sensitive(false);
            progress_lbl.set_text("准备下载更新包…");

            let (tx, rx) = mpsc::channel::<Result<Result<DownloadedUpdate, String>, String>>();
            let existing = downloaded_pkg.borrow().clone();
            std::thread::spawn(move || {
                let pkg = match existing {
                    Some(d) => Ok(d),
                    None => download_and_verify_update(&rel, |msg| {
                        let _ = tx.send(Err(msg.to_string()));
                    }),
                };
                let _ = tx.send(Ok(pkg));
            });

            let downloaded_pkg = downloaded_pkg.clone();
            let progress_lbl = progress_lbl.clone();
            let save_deb_btn = save_deb_btn_handle.clone();
            let install_btn = install_btn_handle.clone();
            glib::timeout_add_local(Duration::from_millis(90), move || match rx.try_recv() {
                Ok(Err(msg)) => {
                    progress_lbl.set_text(&msg);
                    glib::ControlFlow::Continue
                }
                Ok(Ok(Ok(dl))) => {
                    let note = dl.verification_note.clone();
                    let dest_res = save_deb_to_downloads(&dl);
                    *downloaded_pkg.borrow_mut() = Some(dl);
                    match dest_res {
                        Ok(dest) => progress_lbl.set_text(&format!(
                            "{note}\n已保存到：{}",
                            dest.display()
                        )),
                        Err(err) => progress_lbl.set_text(&err),
                    }
                    save_deb_btn.set_sensitive(true);
                    install_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Ok(Ok(Err(err))) => {
                    progress_lbl.set_text(&format!("下载校验失败：{err}"));
                    save_deb_btn.set_sensitive(true);
                    install_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    save_deb_btn.set_sensitive(true);
                    install_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        });
    }

    // Download, verify SHA-256, and install via pkexec
    {
        let latest_release = latest_release.clone();
        let downloaded_pkg = downloaded_pkg.clone();
        let progress_lbl = progress_lbl.clone();
        let notes_view = notes_view.clone();
        let save_deb_btn_handle = save_deb_btn.clone();
        let install_btn_handle = install_btn.clone();
        let recheck_btn_handle = recheck_btn.clone();
        install_btn.connect_clicked(move |_| {
            let Some(rel) = latest_release.borrow().clone() else {
                return;
            };
            install_btn_handle.set_sensitive(false);
            save_deb_btn_handle.set_sensitive(false);
            recheck_btn_handle.set_sensitive(false);
            progress_lbl.set_text("正在下载、校验并准备 Polkit 授权安装…");

            let (tx, rx) = mpsc::channel::<Result<Result<(DownloadedUpdate, String), String>, String>>();
            let existing = downloaded_pkg.borrow().clone();
            std::thread::spawn(move || {
                let dl = match existing {
                    Some(d) => Ok(d),
                    None => download_and_verify_update(&rel, |msg| {
                        let _ = tx.send(Err(msg.to_string()));
                    }),
                };
                let outcome = match dl {
                    Ok(pkg) => {
                        let _ = tx.send(Err(format!(
                            "{}\n正在等待系统授权安装：{}",
                            pkg.verification_note, pkg.install_command_preview
                        )));
                        match install_downloaded_update(&pkg) {
                            Ok(msg) => Ok((pkg, msg)),
                            Err(err) => Err(err),
                        }
                    }
                    Err(err) => Err(err),
                };
                let _ = tx.send(Ok(outcome));
            });

            let downloaded_pkg = downloaded_pkg.clone();
            let progress_lbl = progress_lbl.clone();
            let notes_view = notes_view.clone();
            let save_deb_btn = save_deb_btn_handle.clone();
            let install_btn = install_btn_handle.clone();
            let recheck_btn = recheck_btn_handle.clone();
            glib::timeout_add_local(Duration::from_millis(90), move || match rx.try_recv() {
                Ok(Err(msg)) => {
                    progress_lbl.set_text(&msg);
                    glib::ControlFlow::Continue
                }
                Ok(Ok(Ok((pkg, msg)))) => {
                    record_event(
                        "应用内更新",
                        "PakScope",
                        "pakscope",
                        "GitHub Release",
                        &pkg.install_command_preview,
                        true,
                        &msg,
                    );
                    *downloaded_pkg.borrow_mut() = Some(pkg);
                    progress_lbl.set_text("更新安装完成！");
                    notes_view.buffer().set_text(&msg);
                    recheck_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Ok(Ok(Err(err))) => {
                    record_event(
                        "应用内更新",
                        "PakScope",
                        "pakscope",
                        "GitHub Release",
                        "sudo apt-get install",
                        false,
                        &err,
                    );
                    progress_lbl.set_text("更新未完成");
                    notes_view.buffer().set_text(&err);
                    install_btn.set_sensitive(true);
                    save_deb_btn.set_sensitive(true);
                    recheck_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    install_btn.set_sensitive(true);
                    save_deb_btn.set_sensitive(true);
                    recheck_btn.set_sensitive(true);
                    glib::ControlFlow::Break
                }
            });
        });
    }

    dialog.set_child(Some(&layout));
    dialog.present();
    run_check();
}
