//! Icon in the notification area / menu bar (desktop).
//!
//! The icon stays while the program runs in the background ("keep running
//! when the window is closed"); clicking it brings the window back. Its
//! tooltip shows the number of unread messages, which also appears as badge
//! on the dock (macOS) or task bar icon.

use crate::i18n::{tr, tv};
use crate::state::App;
use crate::windows;
use parking_lot::Mutex;
use serde_json::json;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

static TRAY: Mutex<Option<TrayIcon>> = Mutex::new(None);
static UNREAD: Mutex<u32> = Mutex::new(0);

/// Monochrome template image on macOS (adapts to light/dark menu bars),
/// the coloured symbol elsewhere.
fn image() -> Image<'static> {
    if cfg!(target_os = "macos") {
        Image::from_bytes(include_bytes!("../icons/trayTemplate@2x.png")).expect("tray template icon")
    } else {
        Image::from_bytes(include_bytes!("../icons/tray.png")).expect("tray icon")
    }
}

fn tooltip(lang: &str) -> String {
    let n = *UNREAD.lock();
    if n > 0 {
        format!("{} – {}", windows::TITLE, tv(lang, "newMail", &[("n", &n.to_string())]))
    } else {
        windows::TITLE.to_string()
    }
}

fn build_menu(app: &AppHandle, lang: &str) -> tauri::Result<Menu<tauri::Wry>> {
    Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "tray:open", tr(lang, "trayOpen"), true, None::<&str>)?,
            &MenuItem::with_id(app, "tray:compose", tr(lang, "newMessage"), true, None::<&str>)?,
            &MenuItem::with_id(app, "tray:refresh", tr(lang, "getMail"), true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "tray:quit", tr(lang, "quit"), true, None::<&str>)?,
        ],
    )
}

/// Show or remove the icon (setting "keep running in the background") and
/// translate its menu.
pub fn refresh(app: &AppHandle, enabled: bool) {
    let lang = app.state::<App>().language();
    let mut guard = TRAY.lock();
    if !enabled {
        if let Some(t) = guard.take() {
            let _ = t.set_visible(false);
        }
        return;
    }
    if guard.is_none() {
        let built = TrayIconBuilder::with_id("mails")
            .icon_templated(image())
            .show_menu_on_left_click(false)
            .on_menu_event(|app, e| match e.id().0.as_str() {
                "tray:open" => {
                    windows::show_main(app);
                }
                "tray:compose" => {
                    if let Some(w) = windows::show_main(app) {
                        let _ = tauri::Emitter::emit_to(&w, w.label(), "menu", json!("compose"));
                    }
                }
                "tray:refresh" => windows::to_main(app, "menu", json!("refresh")),
                "tray:quit" => crate::quit(app),
                _ => {}
            })
            .on_tray_icon_event(|tray, e| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                    windows::show_main(tray.app_handle());
                }
            })
            .build(app);
        match built {
            Ok(t) => *guard = Some(t),
            Err(e) => {
                log::warn!("tray: {e}");
                return;
            }
        }
    }
    if let Some(t) = guard.as_ref() {
        if let Ok(menu) = build_menu(app, &lang) {
            let _ = t.set_menu(Some(menu));
        }
        let _ = t.set_tooltip(Some(tooltip(&lang)));
    }
}

/// Is the icon shown (closing the last window then keeps the program running)?
pub fn active() -> bool {
    TRAY.lock().is_some()
}

/// Number of unread messages: badge, task bar overlay and tooltip.
/// `overlay` is a small PNG (data: URL) drawn by the window for Windows.
pub fn set_unread(app: &AppHandle, count: u32, overlay: Option<&str>) {
    *UNREAD.lock() = count;
    let lang = app.state::<App>().language();
    if let Some(t) = TRAY.lock().as_ref() {
        let _ = t.set_tooltip(Some(tooltip(&lang)));
    }
    let Some(win) = windows::last_main(app) else { return };
    #[cfg(target_os = "windows")]
    {
        let img = overlay
            .filter(|_| count > 0)
            .and_then(|u| u.split_once(";base64,").map(|(_, b)| b.to_string()))
            .and_then(|b| base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b).ok())
            .and_then(|bytes| Image::from_bytes(&bytes).ok().map(|i| i.to_owned()));
        let _ = win.window().set_overlay_icon(img);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = overlay;
        let _ = win.set_badge_count(if count > 0 { Some(count as i64) } else { None });
    }
}
