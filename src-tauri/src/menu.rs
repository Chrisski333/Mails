//! Native application menu (desktop) with the usual mail shortcuts.
//!
//! Every entry is labelled from the translations (i18n.rs), so the menu
//! speaks the language chosen in the settings on every system. Clipboard
//! entries use the system's own items (they act on the focused text field);
//! all other entries send a command to a window ("menu" event), which the
//! interface handles (app.js onMenu / message.js).

use crate::i18n::tr;
use crate::state::App;
use crate::windows;
use serde_json::{Value, json};
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime, Wry};

/// Commands a message window handles itself; all others go to the main window.
const MESSAGE_WINDOW_COMMANDS: [&str; 10] =
    ["reply", "replyAll", "forward", "delete", "junk", "notJunk", "print", "savePdf", "block", "addSender"];

/// "Settings" → "Settings…" (entries that open a dialog end in an ellipsis).
fn dots(s: String) -> String {
    if s.trim_end().ends_with('…') { s } else { format!("{s}…") }
}

/// Build the menu for the language `lang` and the current settings.
pub fn build(app: &AppHandle, lang: &str, settings: &Value) -> tauri::Result<Menu<Wry>> {
    let t = |k: &str| tr(lang, k);
    let item = |id: &str, label: String, accel: Option<&str>| MenuItem::with_id(app, id, label, true, accel);
    let check = |id: &str, label: String, on: bool| CheckMenuItem::with_id(app, id, label, true, on, None::<&str>);
    let sep = || PredefinedMenuItem::separator(app);
    let mac = cfg!(target_os = "macos");
    let pane = settings["readingPane"].as_str().unwrap_or("right");
    let font = settings["fontSize"].as_str().unwrap_or("normal");

    let import_export = Submenu::with_items(
        app,
        t("importExport"),
        true,
        &[
            &item("importThunderbird", dots(t("importThunderbird")), None)?,
            &item("importMessages", dots(t("importMessages")), None)?,
            &item("importPst", dots(t("importPst")), None)?,
            &item("exportFolder", dots(t("exportFolder")), None)?,
            &item("exportAccount", dots(t("exportAccount")), None)?,
            &sep()?,
            &item("importContacts", dots(t("importContacts")), None)?,
            &item("exportContacts", dots(t("exportContacts")), None)?,
            &sep()?,
            &item("backup", dots(t("backup")), None)?,
            &item("restore", dots(t("restore")), None)?,
        ],
    )?;

    let file = Submenu::with_id(app, "m-file", t("menuFile"), true)?;
    file.append_items(&[
        &item("compose", t("newMessage"), Some("CmdOrCtrl+N"))?,
        &item("app:newWindow", t("newWindow"), Some("CmdOrCtrl+Shift+N"))?,
        &item("addAccount", dots(t("addAccount")), None)?,
        &item("groups", dots(t("manageGroups")), None)?,
        &sep()?,
        &item("addressBook", dots(t("addressBook")), Some("CmdOrCtrl+Shift+B"))?,
        &item("rules", dots(t("rules")), None)?,
        &item("encryption", dots(t("encryptionKeys")), None)?,
        &sep()?,
        &import_export,
        &item("scheduled", dots(t("scheduled")), None)?,
        &item("templates", dots(t("templatesSnippets")), None)?,
        &sep()?,
        &item("print", t("print"), Some("CmdOrCtrl+P"))?,
        &item("savePdf", t("savePdf"), Some("CmdOrCtrl+Shift+P"))?,
    ])?;
    if !mac {
        file.append_items(&[&sep()?, &item("settings", dots(t("settings")), Some("CmdOrCtrl+,"))?])?;
    }
    file.append(&sep()?)?;
    if mac {
        file.append(&PredefinedMenuItem::close_window(app, Some(&t("menuCloseWindow")))?)?;
    } else {
        file.append(&item("app:quit", t("quit"), Some("CmdOrCtrl+Q"))?)?;
    }

    let edit = Submenu::with_items(
        app,
        t("menuEdit"),
        true,
        &[
            // Undo / redo: in a text field the field's own undo, otherwise
            // the last action on messages - the window decides (app.js).
            &item("undo", t("menuUndo"), Some("CmdOrCtrl+Z"))?,
            &item("redo", t("menuRedo"), Some(if mac { "Shift+Cmd+Z" } else { "Ctrl+Y" }))?,
            &sep()?,
            &PredefinedMenuItem::cut(app, Some(&t("menuCut")))?,
            &PredefinedMenuItem::copy(app, Some(&t("menuCopy")))?,
            &PredefinedMenuItem::paste(app, Some(&t("menuPaste")))?,
            &item("app:pastePlain", t("menuPastePlain"), Some(if mac { "Alt+Shift+Cmd+V" } else { "Ctrl+Shift+V" }))?,
            &PredefinedMenuItem::select_all(app, Some(&t("menuSelectAll")))?,
            &sep()?,
            &item("advancedSearch", dots(t("advancedSearch")), Some("CmdOrCtrl+Shift+F"))?,
        ],
    )?;

    let message = Submenu::with_items(
        app,
        t("menuMessage"),
        true,
        &[
            &item("refresh", t("getMail"), Some("CmdOrCtrl+Shift+T"))?,
            &item("reply", t("reply"), Some("CmdOrCtrl+R"))?,
            &item("replyAll", t("replyAll"), Some("CmdOrCtrl+Shift+R"))?,
            &item("forward", t("forward"), Some("CmdOrCtrl+L"))?,
            &item("openWindow", t("openInWindow"), None)?,
            &sep()?,
            &item("flag", t("toggleFlag"), None)?,
            &item("tag", dots(t("tags")), None)?,
            &item("manageTags", dots(t("manageTags")), None)?,
            &item("unread", t("markUnread"), None)?,
            &item("snooze", dots(t("snooze")), None)?,
            &sep()?,
            &item("junk", t("markSpam"), None)?,
            &item("notJunk", t("notSpam"), None)?,
            &item("block", t("blockSender"), None)?,
            &item("addSender", t("addToContacts"), None)?,
        ],
    )?;

    let reading = Submenu::with_items(
        app,
        t("readingPane"),
        true,
        &[
            &check("paneRight", t("readingPane_right"), pane == "right")?,
            &check("paneBottom", t("readingPane_bottom"), pane == "bottom")?,
            &check("paneOff", t("readingPane_off"), pane == "off")?,
        ],
    )?;
    let fonts = Submenu::with_items(
        app,
        t("fontSize"),
        true,
        &[
            &check("fontSmall", t("fontSize_small"), font == "small")?,
            &check("fontNormal", t("fontSize_normal"), font == "normal")?,
            &check("fontLarge", t("fontSize_large"), font == "large")?,
            &check("fontLarger", t("fontSize_larger"), font == "larger")?,
        ],
    )?;
    let view = Submenu::with_items(
        app,
        t("menuView"),
        true,
        &[
            &item("toggleThreads", t("conversationView"), None)?,
            &item("folderAttachments", t("folderAttachments"), None)?,
            &sep()?,
            &reading,
            &check("toggleQuickFilter", t("quickFilterBar"), settings["quickFilterBar"] != false)?,
            &check("toggleCompact", t("compactList"), settings["compactList"] == true)?,
            &check("toggleListPhotos", t("listPhotos"), settings["listPhotos"] != false)?,
            &fonts,
            &sep()?,
            &item("app:reload", t("menuReload"), None)?,
            &sep()?,
            &item("app:zoomReset", t("menuActualSize"), Some("CmdOrCtrl+0"))?,
            &item("app:zoomIn", t("menuZoomIn"), Some("CmdOrCtrl+Plus"))?,
            &item("app:zoomOut", t("menuZoomOut"), Some("CmdOrCtrl+-"))?,
            &sep()?,
            &item("app:fullscreen", t("menuFullScreen"), Some(if mac { "Ctrl+Cmd+F" } else { "F11" }))?,
        ],
    )?;

    let window = Submenu::with_items(app, t("menuWindow"), true, &[&PredefinedMenuItem::minimize(app, Some(&t("menuMinimize")))?])?;
    if mac {
        window.append_items(&[&PredefinedMenuItem::maximize(app, Some(&t("menuZoomWindow")))?])?;
    } else {
        window.append(&PredefinedMenuItem::close_window(app, Some(&t("menuCloseWindow")))?)?;
    }

    let help = Submenu::with_items(
        app,
        t("menuHelp"),
        true,
        &[
            &item("help", t("menuHelpContents"), None)?,
            &item("shortcuts", t("shortcuts"), Some("F1"))?,
            &item("app:checkUpdates", t("checkUpdates"), None)?,
        ],
    )?;

    let menu = Menu::new(app)?;
    if mac {
        let name = windows::TITLE;
        let app_menu = Submenu::with_items(
            app,
            name,
            true,
            &[
                &PredefinedMenuItem::about(app, Some(&t("menuAbout")), None)?,
                &sep()?,
                &item("settings", dots(t("settings")), Some("CmdOrCtrl+,"))?,
                &sep()?,
                &PredefinedMenuItem::services(app, Some(&t("menuServices")))?,
                &sep()?,
                &PredefinedMenuItem::hide(app, Some(&t("menuHide")))?,
                &PredefinedMenuItem::hide_others(app, Some(&t("menuHideOthers")))?,
                &PredefinedMenuItem::show_all(app, Some(&t("menuShowAll")))?,
                &sep()?,
                &PredefinedMenuItem::quit(app, Some(&t("menuQuitApp")))?,
            ],
        )?;
        menu.append(&app_menu)?;
    }
    menu.append_items(&[&file, &edit, &message, &view, &window, &help])?;
    Ok(menu)
}

/// (Re)build the menu - after a change of language or view settings.
pub fn refresh(app: &AppHandle) {
    let state = app.state::<App>();
    let settings = state.store().map(|s| s.settings()).unwrap_or(Value::Null);
    let lang = state.language();
    match build(app, &lang, &settings) {
        Ok(menu) => {
            let _ = app.set_menu(menu);
        }
        Err(e) => log::warn!("menu: {e}"),
    }
}

/// The focused window, if it belongs to this program.
fn focused<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::WebviewWindow<R>> {
    app.webview_windows().into_values().find(|w| w.is_focused().unwrap_or(false))
}

/// A menu entry was chosen.
pub fn on_event(app: &AppHandle, event: MenuEvent) {
    let id = event.id().0.as_str();
    let win = focused(app);
    match id {
        "app:newWindow" => {
            let _ = windows::open_main(app, None);
        }
        "app:quit" => crate::quit(app),
        "app:checkUpdates" => crate::updater::check_now(app, true),
        "app:reload" => {
            if let Some(w) = win {
                let _ = w.eval("location.reload()");
            }
        }
        "app:zoomIn" | "app:zoomOut" | "app:zoomReset" => {
            if let Some(w) = win {
                crate::zoom(&w, id);
            }
        }
        "app:fullscreen" => {
            if let Some(w) = win {
                let full = w.is_fullscreen().unwrap_or(false);
                let _ = w.set_fullscreen(!full);
            }
        }
        "app:pastePlain" => crate::paste_plain(app, win),
        cmd => send(app, win, cmd),
    }
    // Check items keep their own tick; the window saves the setting, which
    // rebuilds the menu (state:changed) with the right marks.
}

/// Send a menu command to the right window.
fn send(app: &AppHandle, win: Option<tauri::WebviewWindow>, cmd: &str) {
    if let Some(w) = &win {
        let label = w.label().to_string();
        if windows::is_message(&label) && MESSAGE_WINDOW_COMMANDS.contains(&cmd) {
            let _ = w.emit_to(label.as_str(), "menu", json!(cmd));
            return;
        }
        if windows::is_main(&label) {
            app.state::<App>().set_last_main(&label);
            let _ = w.emit_to(label.as_str(), "menu", json!(cmd));
            return;
        }
    }
    if let Some(main) = windows::show_main(app) {
        let _ = main.emit_to(main.label(), "menu", json!(cmd));
    }
}
