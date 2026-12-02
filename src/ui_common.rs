//! Shared GTK4 / Libadwaita UI helpers for PakScope.
use adw::gtk;
use adw::prelude::*;
use gtk::glib;
use pakscope::settings::ThemeMode;
use std::cell::RefCell;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

pub fn label(text: &str, class: &str) -> gtk::Label {
    let w = gtk::Label::new(Some(text));
    w.set_xalign(0.0);
    if !class.is_empty() {
        w.add_css_class(class);
    }
    w
}

pub fn image(name: &str, px: i32) -> gtk::Image {
    let w = gtk::Image::from_icon_name(name);
    w.set_pixel_size(px);
    w
}

pub fn icon_button(name: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(name)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("flat");
    button
}

pub fn clear(box_: &gtk::Box) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
}

pub fn copy_to_clipboard(text: &str) {
    if let Some(display) = gtk::gdk::Display::default() {
        display.clipboard().set_text(text);
    }
}

pub fn open_path_in_file_manager(raw_path: &str) {
    let p = Path::new(raw_path);
    let target = if p.is_dir() {
        p
    } else {
        p.parent().unwrap_or(p)
    };
    if target.exists() {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

pub fn format_size_kib(size_kib: Option<u64>) -> String {
    match size_kib {
        Some(k) if k >= 1024 * 1024 => format!("{:.2} GiB", k as f64 / (1024.0 * 1024.0)),
        Some(k) if k >= 1024 => format!("{:.1} MiB", k as f64 / 1024.0),
        Some(k) => format!("{k} KiB"),
        None => "未提供".into(),
    }
}

pub fn message(parent: &impl IsA<gtk::Window>, title: &str, text: &str) {
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message(title)
        .detail(text)
        .buttons(["确定"])
        .default_button(0)
        .build();
    dialog.show(Some(parent));
}

pub fn apply_theme(mode: ThemeMode) {
    let scheme = match mode {
        ThemeMode::System => adw::ColorScheme::Default,
        ThemeMode::Light => adw::ColorScheme::ForceLight,
        ThemeMode::Dark => adw::ColorScheme::ForceDark,
    };
    adw::StyleManager::default().set_color_scheme(scheme);
}

fn sync_dark_class(widget: &gtk::Widget, is_dark: bool) {
    if is_dark {
        widget.add_css_class("pakscope-dark");
    } else {
        widget.remove_css_class("pakscope-dark");
    }
}

/// Bind `.pakscope-dark` to a window and keep it synced with live Libadwaita theme switches.
pub fn bind_dark_class(window: &impl IsA<gtk::Window>) {
    let win: gtk::Window = window.as_ref().clone();
    let widget: gtk::Widget = win.clone().upcast();
    let manager = adw::StyleManager::default();
    sync_dark_class(&widget, manager.is_dark());

    let weak = widget.downgrade();
    let handler_id = manager.connect_dark_notify(move |mgr| {
        if let Some(w) = weak.upgrade() {
            sync_dark_class(&w, mgr.is_dark());
        }
    });
    let handler_cell = RefCell::new(Some(handler_id));
    win.connect_close_request(move |_| {
        if let Some(id) = handler_cell.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
        glib::Propagation::Proceed
    });
}

/// Run a blocking job off the GTK main thread and deliver its result once on the main loop.
pub fn spawn_bg<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(Option<T>) + 'static,
) {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    let mut on_done = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(80), move || match receiver.try_recv() {
        Ok(value) => {
            if let Some(cb) = on_done.take() {
                cb(Some(value));
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => {
            if let Some(cb) = on_done.take() {
                cb(None);
            }
            glib::ControlFlow::Break
        }
    });
}
