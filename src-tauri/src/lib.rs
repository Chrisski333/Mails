//! AUTEVICO Bureau Mails - the core of the program.
//!
//! The program has two halves:
//!
//! * the **interface** (folder `ui/`): HTML, CSS and JavaScript shown in the
//!   system's web view (WebView2 on Windows, WKWebView on macOS and iOS,
//!   WebKitGTK on Linux, Android System WebView);
//! * this **core** in Rust: mail protocols (IMAP, POP3, SMTP, Gmail API,
//!   Microsoft Graph, JMAP), storage, search, encryption, contacts, rules,
//!   import/export - and everything that touches the operating system
//!   (windows, menus, tray, notifications, files, default mail program).
//!
//! The interface talks to the core through ONE command, `api` (api.rs),
//! which dispatches on a channel name such as "mail:list". `ui/bridge.js`
//! wraps it as `window.mails`. Events flow back through Tauri's event system
//! (new mail, progress, menu commands).

#![recursion_limit = "512"]

pub mod api;
pub mod autoconfig;
pub mod contacts;
pub mod error;
pub mod filelink;
pub mod files;
pub mod i18n;
pub mod json;
pub mod crypto;
pub mod keystore;
pub mod mail;
pub mod net;
pub mod oauth;
pub mod portable;
pub mod print;
pub mod providers;
pub mod scheduler;
pub mod secrets;
pub mod shared;
pub mod state;
pub mod store;
pub mod sysindex;
pub mod system;
pub mod updater;
pub mod windows;

#[cfg(desktop)]
pub mod menu;
#[cfg(desktop)]
pub mod tray;

use serde_json::Value;
use state::App;
use std::path::PathBuf;
use tauri::{AppHandle, Manager, RunEvent, WebviewWindow, WindowEvent};

/// End the program (also when "keep running in the background" is on).
pub fn quit(app: &AppHandle) {
    app.exit(0);
}

/// Open a web address in the user's browser (only http, https, mailto).
pub fn open_url(app: &AppHandle, url: &str) -> Result<(), error::ApiError> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")) {
        return Err(error::ApiError::msg("Only web addresses can be opened."));
    }
    use tauri_plugin_opener::OpenerExt;
    app.opener().open_url(url, None::<&str>).map_err(|e| error::ApiError::msg(e.to_string()))
}

/// Zoom of the page in a window (menu View → Zoom).
pub fn zoom(win: &WebviewWindow, cmd: &str) {
    static LEVELS: parking_lot::Mutex<Vec<(String, f64)>> = parking_lot::Mutex::new(Vec::new());
    let mut levels = LEVELS.lock();
    let label = win.label().to_string();
    let now = levels.iter().find(|(l, _)| *l == label).map_or(1.0, |(_, z)| *z);
    let next: f64 = match cmd {
        "app:zoomIn" => (now * 1.1).min(3.0),
        "app:zoomOut" => (now / 1.1).max(0.5),
        _ => 1.0,
    };
    levels.retain(|(l, _)| *l != label);
    levels.push((label, next));
    let _ = win.set_zoom(next);
}

/// Edit → Paste as plain text: insert the clipboard's text without formatting.
#[cfg(desktop)]
pub fn paste_plain(app: &AppHandle, win: Option<WebviewWindow>) {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let (Some(w), Ok(text)) = (win, app.clipboard().read_text()) else { return };
    let js = format!("document.execCommand('insertText', false, {})", Value::String(text));
    let _ = w.eval(js);
}

/// Where the data lives: the portable folder next to the program, or the
/// usual folder of the operating system for this program.
fn data_dirs(app: &AppHandle) -> (PathBuf, PathBuf, bool) {
    let default = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("mails"));
    match portable::find_data_dir() {
        Some(dir) => (dir, default, true),
        None => (default.clone(), default, false),
    }
}

/// A mailto: address that reached the program: open the composer.
pub fn handle_mailto(app: &AppHandle, url: &str) {
    let Some(fields) = api::parse_mailto(url) else { return };
    if windows::last_main(app).is_some() {
        if let Some(w) = windows::show_main(app) {
            use tauri::Emitter;
            let _ = w.emit_to(w.label(), "mailto", fields);
        }
    } else {
        *app.state::<App>().pending_mailto.lock() = Some(fields);
    }
}

/// Arguments of a second start (Windows, Linux) or of the first one.
fn handle_args(app: &AppHandle, args: &[String]) -> bool {
    let mut handled = false;
    for a in args.iter().skip(1) {
        if a.to_ascii_lowercase().starts_with("mailto:") {
            handle_mailto(app, a);
            handled = true;
        } else if a.to_ascii_lowercase().ends_with(".eml") && !a.starts_with('-') && std::path::Path::new(a).is_file() {
            api::open_eml_file(app, PathBuf::from(a));
            handled = true;
        }
    }
    handled
}

/// Open the main window - after the portable start window if needed.
fn start(app: &AppHandle) {
    let state = app.state::<App>();
    if let Some(p) = &state.portable {
        if p.needs() != portable::Needs::None {
            api::open_portable_window(app);
            return;
        }
        let _ = p.unlock("");
    }
    after_unlock(app);
}

/// Everything that needs the (unlocked) data.
pub fn after_unlock(app: &AppHandle) {
    let state = app.state::<App>();
    let settings = state.store().map(|s| s.settings()).unwrap_or(Value::Null);
    apply_theme(app, &settings);
    #[cfg(desktop)]
    {
        menu::refresh(app);
        tray::refresh(app, settings["showTray"] != false);
    }
    if let Err(e) = windows::open_main(app, None) {
        log::error!("window: {e}");
    }
    let args: Vec<String> = std::env::args().collect();
    handle_args(app, &args);
    api::start_background(app);
    // Look for a new version a little after start-up, then twice a day.
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        loop {
            let on = handle.state::<App>().store().map(|s| s.settings()["autoUpdate"] != false).unwrap_or(false);
            if on {
                updater::check_now(&handle, false);
            }
            tokio::time::sleep(std::time::Duration::from_secs(12 * 3600)).await;
        }
    });
}

/// Light, dark or the system's choice for the native parts (title bars,
/// menus, dialogs) - the interface follows through prefers-color-scheme.
pub fn apply_theme(app: &AppHandle, settings: &Value) {
    let theme = match settings["theme"].as_str() {
        Some("light") => Some(tauri::Theme::Light),
        Some("dark") => Some(tauri::Theme::Dark),
        _ => None,
    };
    app.set_theme(theme);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();

    // A second start hands its arguments (mailto:, .eml) to the running
    // program, which shows its window instead.
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            if !handle_args(app, &argv) {
                windows::show_main(app);
            }
        }));
    }

    builder = builder
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_process::init());
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    let app = builder
        .invoke_handler(tauri::generate_handler![api::api, api::store_file])
        .setup(|app| {
            let handle = app.handle().clone();
            let (data, default, portable) = data_dirs(&handle);
            std::fs::create_dir_all(&data)?;
            app.manage(App::new(data, default, portable, app.package_info().version.to_string()));

            // mailto: links (iOS, Android, macOS; Windows/Linux through argv).
            use tauri_plugin_deep_link::DeepLinkExt;
            let h = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    let s = url.to_string();
                    if s.to_ascii_lowercase().starts_with("mailto:") {
                        handle_mailto(&h, &s);
                    } else {
                        api::handle_deep_link(&h, &s);
                    }
                }
            });
            #[cfg(desktop)]
            app.on_menu_event(menu::on_event);
            start(&handle);
            Ok(())
        })
        .on_window_event(|win, event| {
            let label = win.label().to_string();
            match event {
                WindowEvent::Focused(true) if windows::is_main(&label) => {
                    win.app_handle().state::<App>().set_last_main(&label);
                }
                #[cfg(desktop)]
                WindowEvent::CloseRequested { api, .. } if windows::is_main(&label) => {
                    // "Keep running in the background": closing the last main
                    // window only hides it; further windows close.
                    let app = win.app_handle();
                    let mains = app.webview_windows().keys().filter(|l| windows::is_main(l)).count();
                    let keep = app.state::<App>().store().map(|s| s.settings()["closeToTray"] == true).unwrap_or(false);
                    if mains == 1 && keep && tray::active() {
                        api.prevent_close();
                        let _ = win.hide();
                    }
                }
                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the program");

    app.run(|app, event| match event {
        // Files opened with the program on macOS (.eml) and mailto: links.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        RunEvent::Opened { urls } => {
            for url in urls {
                if url.scheme() == "file" {
                    if let Ok(p) = url.to_file_path() {
                        api::open_eml_file(app, p);
                    }
                } else if url.scheme() == "mailto" {
                    handle_mailto(app, url.as_str());
                }
            }
        }
        // macOS: clicking the dock icon without open windows.
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { has_visible_windows: false, .. } => {
            windows::show_main(app);
        }
        RunEvent::ExitRequested { api, code, .. } => {
            // Messages held back for "Undo send" go out before the end.
            if code.is_none() && api::flush_before_exit(app) {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => api::shutdown(app),
        _ => {}
    });
}
