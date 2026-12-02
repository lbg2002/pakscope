//! Local audit history viewer for PakScope uninstall and update actions.
use crate::ui_common::{bind_dark_class, clear, copy_to_clipboard, label, message};
use adw::gtk;
use adw::prelude::*;
use pakscope::history::{clear_history, history_path, load_history};
use std::rc::Rc;

fn render_entries(container: &gtk::Box) {
    clear(container);
    let entries = load_history();
    if entries.is_empty() {
        let empty = label("暂无本地操作记录。每次安全卸载或软件更新后都会自动记录在此。", "empty-message");
        empty.set_margin_top(24);
        empty.set_margin_bottom(24);
        empty.set_wrap(true);
        container.append(&empty);
        return;
    }

    for entry in entries {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("history-card");

        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = label(&format!("{} · {}", entry.action, entry.app_name), "app-name");
        title.set_hexpand(true);
        title.set_wrap(true);
        top.append(&title);

        let badge = label(
            if entry.success { "成功" } else { "失败" },
            "flag-chip",
        );
        badge.add_css_class(if entry.success {
            "chip-scope"
        } else {
            "chip-broken"
        });
        top.append(&badge);
        card.append(&top);

        let meta = label(
            &format!(
                "{}  ·  {}  ·  {}",
                entry.timestamp, entry.source, entry.app_id
            ),
            "muted",
        );
        meta.set_wrap(true);
        card.append(&meta);

        if !entry.command.is_empty() {
            let cmd_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let cmd = label(&entry.command, "command-preview");
            cmd.set_hexpand(true);
            cmd.set_wrap(true);
            cmd.set_selectable(true);
            cmd_row.append(&cmd);

            let copy_btn = gtk::Button::with_label("复制");
            copy_btn.add_css_class("flat");
            let text = entry.command.clone();
            copy_btn.connect_clicked(move |_| copy_to_clipboard(&text));
            cmd_row.append(&copy_btn);
            card.append(&cmd_row);
        }

        if !entry.detail.trim().is_empty() {
            let detail = label(entry.detail.trim(), "info-value");
            detail.set_wrap(true);
            detail.set_selectable(true);
            card.append(&detail);
        }

        container.append(&card);
    }
}

pub fn open(parent: &adw::ApplicationWindow) {
    let dialog = gtk::Window::builder()
        .title("PakScope · 操作审计历史")
        .transient_for(parent)
        .modal(true)
        .default_width(680)
        .default_height(560)
        .build();
    bind_dark_class(&dialog);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    layout.set_margin_top(16);
    layout.set_margin_bottom(16);

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = label("本地操作历史记录（最多保留最近 200 条）", "panel-title");
    title.set_hexpand(true);
    header.append(&title);

    let refresh_btn = gtk::Button::with_label("刷新");
    let clear_btn = gtk::Button::with_label("清空历史");
    clear_btn.add_css_class("destructive-action");
    header.append(&refresh_btn);
    header.append(&clear_btn);
    layout.append(&header);

    if let Some(path) = history_path() {
        let p = label(&format!("存储位置：{}", path.display()), "muted");
        p.set_selectable(true);
        p.set_wrap(true);
        layout.append(&p);
    }

    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
    render_entries(&list_box);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_child(Some(&list_box));
    layout.append(&scroll);

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_halign(gtk::Align::End);
    let close_btn = gtk::Button::with_label("关闭");
    {
        let dialog = dialog.clone();
        close_btn.connect_clicked(move |_| dialog.close());
    }
    footer.append(&close_btn);
    layout.append(&footer);

    {
        let list_box = list_box.clone();
        refresh_btn.connect_clicked(move |_| render_entries(&list_box));
    }

    {
        let dialog_win = dialog.clone();
        let list_box = Rc::new(list_box.clone());
        clear_btn.connect_clicked(move |_| {
            let confirm = gtk::AlertDialog::builder()
                .modal(true)
                .message("清空本地操作历史？")
                .detail("此操作不可撤销，仅删除 PakScope 自身记录的审计日志，不影响系统包状态。")
                .buttons(["取消", "确认清空"])
                .cancel_button(0)
                .default_button(1)
                .build();
            let dialog_win_inner = dialog_win.clone();
            let list_box = list_box.clone();
            confirm.choose(
                Some(&dialog_win),
                None::<&gtk::gio::Cancellable>,
                move |resp| {
                    if resp == Ok(1) {
                        match clear_history() {
                            Ok(()) => render_entries(&list_box),
                            Err(err) => message(&dialog_win_inner, "清空失败", &err),
                        }
                    }
                },
            );
        });
    }

    dialog.set_child(Some(&layout));
    dialog.present();
}
