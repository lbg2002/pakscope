//! Confirmation UI for opt-in software removal with option toggles, APT simulation guard, and audit history.
use crate::ui_common::{bind_dark_class, format_size_kib, label, message, spawn_bg};
use adw::gtk;
use adw::prelude::*;
use pakscope::history::record_event;
use pakscope::operations::{
    apt_simulate, execute_verified, removal_plan_with_options, RemovalMode, RemovalOptions,
    RemovalPlan,
};
use pakscope::scanner::{AppEntry, Source};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub fn open(
    parent: &adw::ApplicationWindow,
    app: &AppEntry,
    initial_mode: RemovalMode,
    custom_appimage_dirs: Vec<String>,
    on_removed: Rc<dyn Fn(Source)>,
) {
    let mut initial_opts = RemovalOptions::with_mode(initial_mode);
    initial_opts.custom_appimage_dirs = custom_appimage_dirs;

    let initial_plan = match removal_plan_with_options(app, &initial_opts) {
        Ok(plan) => plan,
        Err(err) => {
            message(parent, "无法安全卸载", &err);
            return;
        }
    };

    let dialog = gtk::Window::builder()
        .title(format!("安全卸载 · {}", app.name))
        .transient_for(parent)
        .modal(true)
        .default_width(600)
        .default_height(520)
        .build();
    bind_dark_class(&dialog);

    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    layout.set_margin_top(18);
    layout.set_margin_bottom(18);

    let heading = label(
        &format!("{}  ·  {}", app.name, app.source.label()),
        "title-3",
    );
    heading.set_wrap(true);
    layout.append(&heading);

    let sub = label(&format!("标识：{}  ·  版本：{}", app.id, app.version), "muted");
    sub.set_wrap(true);
    layout.append(&sub);

    // Option toggles box
    let options_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    options_box.add_css_class("settings-card");

    let opts_state = Rc::new(RefCell::new(initial_opts));
    let plan_state = Rc::new(RefCell::new(initial_plan.clone()));
    let checked_summary = Rc::new(RefCell::new(None::<String>));
    let sim_generation = Rc::new(Cell::new(0u64));

    let command_lbl = label(&initial_plan.command, "command-preview");
    command_lbl.set_selectable(true);
    command_lbl.set_wrap(true);

    let note_lbl = label(&initial_plan.note, "dim-label");
    note_lbl.set_wrap(true);

    let banner = label("", "banner-box");
    banner.set_wrap(true);
    banner.set_visible(false);

    let impact = gtk::TextView::new();
    impact.set_editable(false);
    impact.set_cursor_visible(false);
    impact.set_monospace(true);
    impact.set_wrap_mode(gtk::WrapMode::WordChar);
    impact.set_left_margin(10);
    impact.set_right_margin(10);
    impact.set_top_margin(8);
    impact.set_bottom_margin(8);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_min_content_height(130);
    scroll.set_child(Some(&impact));

    let status_lbl = label("", "muted");
    status_lbl.set_wrap(true);
    status_lbl.set_selectable(true);

    let execute_button = gtk::Button::with_label(if app.source == Source::Manual {
        "确认清理快捷方式"
    } else {
        "确认卸载"
    });
    execute_button.add_css_class("destructive-action");

    let app_for_refresh = app.clone();
    let refresh_plan: Rc<dyn Fn()> = {
        let opts_state = opts_state.clone();
        let plan_state = plan_state.clone();
        let checked_summary = checked_summary.clone();
        let sim_generation = sim_generation.clone();
        let command_lbl = command_lbl.clone();
        let note_lbl = note_lbl.clone();
        let banner = banner.clone();
        let impact = impact.clone();
        let execute_button = execute_button.clone();
        Rc::new(move || {
            let opts = opts_state.borrow().clone();
            match removal_plan_with_options(&app_for_refresh, &opts) {
                Ok(plan) => {
                    command_lbl.set_text(&plan.command);
                    note_lbl.set_text(&plan.note);
                    *plan_state.borrow_mut() = plan.clone();
                    *checked_summary.borrow_mut() = None;
                    banner.set_visible(false);
                    banner.remove_css_class("banner-warning");
                    banner.remove_css_class("banner-danger");

                    if plan.requires_apt_preview {
                        let gen = sim_generation.get().wrapping_add(1);
                        sim_generation.set(gen);
                        execute_button.set_sensitive(false);
                        impact.buffer().set_text("正在模拟 APT 卸载影响，请稍候…");

                        let app_item = app_for_refresh.clone();
                        let opts_item = opts.clone();
                        let sim_generation = sim_generation.clone();
                        let checked_summary = checked_summary.clone();
                        let banner = banner.clone();
                        let impact = impact.clone();
                        let execute_button = execute_button.clone();
                        spawn_bg(
                            move || apt_simulate(&app_item, &opts_item),
                            move |res| {
                                if sim_generation.get() != gen {
                                    return;
                                }
                                match res {
                                    Some(Ok(sim)) => {
                                        impact.buffer().set_text(&sim.summary_text);
                                        if !sim.blocked_critical.is_empty() {
                                            banner.set_text(&format!(
                                                "⛔ 安全拦截：卸载此包将连带移除关键系统/桌面组件 [{}]，已禁止执行！",
                                                sim.blocked_critical.join(", ")
                                            ));
                                            banner.add_css_class("banner-danger");
                                            banner.set_visible(true);
                                            execute_button.set_sensitive(false);
                                        } else {
                                            if sim.affected_count > 15 {
                                                banner.set_text(&format!(
                                                    "⚠️ 本次操作预计影响 {} 个软件包，请仔细核对下方清单后再确认。",
                                                    sim.affected_count
                                                ));
                                                banner.add_css_class("banner-warning");
                                                banner.set_visible(true);
                                            }
                                            *checked_summary.borrow_mut() = Some(sim.summary_text);
                                            execute_button.set_sensitive(true);
                                        }
                                    }
                                    Some(Err(err)) => {
                                        impact.buffer().set_text(&format!(
                                            "模拟失败：{err}\n已禁止自动执行，可复制命令自行核查。"
                                        ));
                                        banner.set_text("⛔ APT 模拟未通过，已锁定执行按钮。");
                                        banner.add_css_class("banner-danger");
                                        banner.set_visible(true);
                                        execute_button.set_sensitive(false);
                                    }
                                    None => {
                                        impact.buffer().set_text("模拟检查中断，已禁用执行。");
                                        execute_button.set_sensitive(false);
                                    }
                                }
                            },
                        );
                    } else {
                        impact.buffer().set_text(
                            "此来源不提供 APT 级依赖预演，请仔细核对上方目标名称、路径与操作命令。",
                        );
                        execute_button.set_sensitive(true);
                    }
                }
                Err(err) => {
                    banner.set_text(&err);
                    banner.add_css_class("banner-danger");
                    banner.set_visible(true);
                    execute_button.set_sensitive(false);
                }
            }
        })
    };

    match app.source {
        Source::Apt => {
            let purge_chk =
                gtk::CheckButton::with_label("同时清除系统级配置文件（apt-get purge）");
            purge_chk.set_active(initial_mode == RemovalMode::Purge);
            let autoremove_chk =
                gtk::CheckButton::with_label("同时清理孤立依赖包（--auto-remove）");
            autoremove_chk.set_active(false);

            {
                let opts_state = opts_state.clone();
                let refresh_plan = refresh_plan.clone();
                purge_chk.connect_toggled(move |chk| {
                    opts_state.borrow_mut().mode = if chk.is_active() {
                        RemovalMode::Purge
                    } else {
                        RemovalMode::KeepConfig
                    };
                    refresh_plan();
                });
            }
            {
                let opts_state = opts_state.clone();
                let refresh_plan = refresh_plan.clone();
                autoremove_chk.connect_toggled(move |chk| {
                    opts_state.borrow_mut().apt_autoremove = chk.is_active();
                    refresh_plan();
                });
            }
            options_box.append(&purge_chk);
            options_box.append(&autoremove_chk);
        }
        Source::Snap => {
            let purge_chk =
                gtk::CheckButton::with_label("彻底清除快照数据（--purge，不保留恢复快照）");
            purge_chk.set_active(initial_mode == RemovalMode::Purge);
            let opts_state = opts_state.clone();
            let refresh_plan = refresh_plan.clone();
            purge_chk.connect_toggled(move |chk| {
                opts_state.borrow_mut().snap_purge = chk.is_active();
                refresh_plan();
            });
            options_box.append(&purge_chk);
        }
        Source::Flatpak => {
            let data_chk = gtk::CheckButton::with_label(
                "同步清除 ~/.var/app 下的专属沙盒数据（--delete-data）",
            );
            data_chk.set_active(initial_mode == RemovalMode::Purge);
            let opts_state = opts_state.clone();
            let refresh_plan = refresh_plan.clone();
            data_chk.connect_toggled(move |chk| {
                opts_state.borrow_mut().flatpak_delete_data = chk.is_active();
                refresh_plan();
            });
            options_box.append(&data_chk);
        }
        Source::AppImage => {
            let trash_chk =
                gtk::CheckButton::with_label("移入系统回收站（推荐；取消勾选则直接永久删除）");
            trash_chk.set_active(true);
            {
                let opts_state = opts_state.clone();
                let refresh_plan = refresh_plan.clone();
                trash_chk.connect_toggled(move |chk| {
                    opts_state.borrow_mut().appimage_use_trash = chk.is_active();
                    refresh_plan();
                });
            }
            options_box.append(&trash_chk);

            if !app.launcher.is_empty() {
                let desk_chk = gtk::CheckButton::with_label("同时移除关联的个人 .desktop 启动器");
                desk_chk.set_active(true);
                let opts_state = opts_state.clone();
                let refresh_plan = refresh_plan.clone();
                desk_chk.connect_toggled(move |chk| {
                    opts_state.borrow_mut().remove_desktop_launcher = chk.is_active();
                    refresh_plan();
                });
                options_box.append(&desk_chk);
            }
        }
        Source::Manual => {
            let trash_chk =
                gtk::CheckButton::with_label("将快捷方式移入回收站（推荐；取消勾选则永久删除）");
            trash_chk.set_active(true);
            let opts_state = opts_state.clone();
            let refresh_plan = refresh_plan.clone();
            trash_chk.connect_toggled(move |chk| {
                opts_state.borrow_mut().appimage_use_trash = chk.is_active();
                refresh_plan();
            });
            options_box.append(&trash_chk);
        }
    }

    let safe_sandbox_paths: Vec<String> = app
        .user_data
        .iter()
        .filter(|d| d.safe_to_trash)
        .map(|d| format!("{} ({})", d.path, format_size_kib(d.size_kib)))
        .collect();
    if !safe_sandbox_paths.is_empty() && app.source != Source::Manual {
        let sandbox_chk = gtk::CheckButton::with_label(&format!(
            "同时将专属沙盒目录移入回收站（默认保留）：{}",
            safe_sandbox_paths.join("、")
        ));
        sandbox_chk.set_active(false);
        let opts_state = opts_state.clone();
        let refresh_plan = refresh_plan.clone();
        sandbox_chk.connect_toggled(move |chk| {
            opts_state.borrow_mut().trash_sandbox_data = chk.is_active();
            refresh_plan();
        });
        options_box.append(&sandbox_chk);
    }

    if options_box.first_child().is_some() {
        layout.append(&options_box);
    }
    layout.append(&command_lbl);
    layout.append(&note_lbl);
    layout.append(&banner);
    layout.append(&scroll);
    layout.append(&status_lbl);

    let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    controls.set_halign(gtk::Align::End);

    let copy = gtk::Button::with_label("复制指令");
    {
        let plan_state = plan_state.clone();
        let status_lbl = status_lbl.clone();
        copy.connect_clicked(move |_| {
            let cmd = plan_state.borrow().command.clone();
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&cmd);
                status_lbl.set_text("已复制等效终端指令到剪贴板");
            }
        });
    }
    controls.append(&copy);

    let close = gtk::Button::with_label("取消");
    {
        let dialog = dialog.clone();
        close.connect_clicked(move |_| dialog.close());
    }
    controls.append(&close);
    controls.append(&execute_button);
    layout.append(&controls);

    dialog.set_child(Some(&layout));

    // Trigger initial plan/simulation render
    refresh_plan();

    {
        let app = app.clone();
        let opts_state = opts_state.clone();
        let plan_state = plan_state.clone();
        let checked_summary = checked_summary.clone();
        let impact = impact.clone();
        let status_lbl = status_lbl.clone();
        let close = close.clone();
        let banner = banner.clone();
        execute_button.connect_clicked(move |button| {
            button.set_sensitive(false);
            close.set_sensitive(false);
            status_lbl.set_text("正在校验并执行操作（如需系统授权请留意弹窗）…");
            let app_item = app.clone();
            let opts = opts_state.borrow().clone();
            let plan: RemovalPlan = plan_state.borrow().clone();
            let expected = checked_summary.borrow().clone();

            let button = button.clone();
            let close = close.clone();
            let impact = impact.clone();
            let status_lbl = status_lbl.clone();
            let banner = banner.clone();
            let on_removed = on_removed.clone();
            let hist_name = app.name.clone();
            let hist_id = app.id.clone();
            let hist_source = app.source.label().to_string();
            let hist_src_enum = app.source;
            let hist_cmd = plan.command.clone();
            let action_label = if hist_src_enum == Source::Manual {
                "清理快捷方式".to_string()
            } else if opts.mode == RemovalMode::Purge {
                "清除配置并卸载".to_string()
            } else {
                "安全卸载".to_string()
            };

            spawn_bg(
                move || execute_verified(&app_item, &opts, &plan, expected.as_deref()),
                move |res| {
                    close.set_label("关闭");
                    close.set_sensitive(true);
                    button.set_visible(false);
                    match res {
                        Some(Ok(output)) => {
                            status_lbl.set_text("操作完成，已写入审计历史并触发定点刷新");
                            impact.buffer().set_text(&output);
                            record_event(
                                &action_label,
                                &hist_name,
                                &hist_id,
                                &hist_source,
                                &hist_cmd,
                                true,
                                &output,
                            );
                            on_removed(hist_src_enum);
                        }
                        Some(Err(err)) => {
                            status_lbl.set_text("操作未完成或已取消");
                            impact.buffer().set_text(&err);
                            banner.set_text("操作未成功，请查看下方详细输出。");
                            banner.add_css_class("banner-danger");
                            banner.set_visible(true);
                            record_event(
                                &action_label,
                                &hist_name,
                                &hist_id,
                                &hist_source,
                                &hist_cmd,
                                false,
                                &err,
                            );
                        }
                        None => {
                            status_lbl.set_text("后台执行线程意外中断，请刷新确认软件状态。");
                        }
                    }
                },
            );
        });
    }

    dialog.present();
}
