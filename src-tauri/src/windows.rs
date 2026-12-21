//! Windows of the program.
//!
//! * **main windows** (`main`, `main-2`, …) - the mail program itself
//!   (ui/index.html). Several can be open; menu commands go to the one used
//!   last.
//! * **message windows** (`message-1`, …) - one message on its own
//!   (ui/message.html), opened by double click.
//! * **portable start window** (`portable`) - master password of the
//!   portable mode (ui/portable.html).
//!
//! On iOS and Android there is exactly one window; the interface adapts to
//! the small screen itself (styles.css, `body.mobile`).

use crate::state::App;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// Product name shown in window titles.
pub const TITLE: &str = "AUTEVICO Bureau Mails";

static COUNTER: AtomicUsize = AtomicUsize::new(1);

/// Is this the label of a main window?
pub fn is_main(label: &str) -> bool {
    label == "main" || label.starts_with("main-")
}

/// Is this the label of a message window?
pub fn is_message(label: &str) -> bool {
    label.starts_with("message-")
}

/// Percent-encode a query value.
fn q(v: &str) -> String {
    url::form_urlencoded::byte_serialize(v.as_bytes()).collect()
}

/// Open a main window; `view` (folder, search …) is handed to it as ?view=.
pub fn open_main(app: &AppHandle, view: Option<&Value>) -> tauri::Result<WebviewWindow> {
    let mains = app.webview_windows().keys().filter(|l| is_main(l)).count();
    let label = if app.get_webview_window("main").is_none() {
        "main".to_string()
    } else {
        format!("main-{}", COUNTER.fetch_add(1, Ordering::Relaxed) + 1)
    };
    let mut page = "index.html".to_string();
    if let Some(v) = view.filter(|v| !v.is_null()) {
        page.push_str(&format!("?view={}", q(&v.to_string())));
    }
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(page.into()));
    #[cfg(desktop)]
    let builder = {
        let b = builder
            .title(TITLE)
            .inner_size(1280.0, 820.0)
            .min_inner_size(900.0, 560.0)
            .disable_drag_drop_handler()
            .visible(true);
        #[cfg(target_os = "macos")]
        let b = b.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
        b
    };
    let win = builder.build()?;
    #[cfg(desktop)]
    if mains > 0 {
        // Each further window a little offset, so it does not hide the others.
        if let Ok(pos) = win.outer_position() {
            let d = 30 * mains as i32;
            let _ = win.set_position(tauri::PhysicalPosition::new(pos.x + d, pos.y + d));
        }
    }
    let _ = mains;
    app.state::<App>().set_last_main(&label);
    Ok(win)
}

/// Open one message in a window of its own.
pub fn open_message(app: &AppHandle, account: &str, folder: &str, uid: &Value, file: Option<&str>) -> tauri::Result<()> {
    let label = format!("message-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
    let mut page = format!("message.html?account={}&folder={}&uid={}", q(account), q(folder), q(&uid.to_string()));
    if let Some(f) = file {
        page.push_str(&format!("&file={}", q(f)));
    }
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(page.into()));
    #[cfg(desktop)]
    let builder = builder.title(TITLE).inner_size(900.0, 820.0).min_inner_size(480.0, 360.0).disable_drag_drop_handler();
    let win = builder.build()?;
    let handle = app.clone();
    let account = account.to_string();
    win.on_window_event(move |e| {
        if let tauri::WindowEvent::Destroyed = e {
            // The message may have been deleted or moved meanwhile.
            to_mains(&handle, "mail:changed", json!({ "accountId": account }));
        }
    });
    Ok(())
}

/// The main window used last (or any main window).
pub fn last_main(app: &AppHandle) -> Option<WebviewWindow> {
    let label = app.state::<App>().last_main();
    app.get_webview_window(&label)
        .or_else(|| app.webview_windows().into_iter().find(|(l, _)| is_main(l)).map(|(_, w)| w))
}

/// Bring a main window to the front (open one when there is none).
pub fn show_main(app: &AppHandle) -> Option<WebviewWindow> {
    let win = match last_main(app) {
        Some(w) => w,
        None => open_main(app, None).ok()?,
    };
    #[cfg(desktop)]
    {
        let _ = win.unminimize();
        let _ = win.show();
    }
    let _ = win.set_focus();
    Some(win)
}

/// Send an event to the main window used last.
pub fn to_main(app: &AppHandle, event: &str, payload: Value) {
    if let Some(w) = last_main(app) {
        let _ = w.emit_to(w.label(), event, payload);
    }
}

/// Send an event to every main window.
pub fn to_mains(app: &AppHandle, event: &str, payload: Value) {
    for (label, w) in app.webview_windows() {
        if is_main(&label) {
            let _ = w.emit_to(label.as_str(), event, payload.clone());
        }
    }
}

/// Send an event to every page window (main and message windows).
pub fn to_all(app: &AppHandle, event: &str, payload: Value) {
    let _ = app.emit(event, payload);
}

/// Send an event to every main window except `from` (several main windows:
/// the others reload what one of them changed).
pub fn to_others(app: &AppHandle, from: &str, event: &str, payload: Value) {
    for (label, w) in app.webview_windows() {
        if label != from && is_main(&label) {
            let _ = w.emit_to(label.as_str(), event, payload.clone());
        }
    }
}
