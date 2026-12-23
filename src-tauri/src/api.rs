//! The one command the interface calls: `api(channel, args)`.
//!
//! The interface (ui/bridge.js) sends a channel name - "mail:list",
//! "settings:save", "contacts:suggest" … - and its arguments as a JSON
//! array. This module checks who asks, runs the matching function and
//! answers with JSON or an [`ApiError`] (message, translatable code, values).
//!
//! After a change, the other main windows are told to reload what changed
//! (several main windows can be open): settings and accounts →
//! "state:changed", messages → "mail:changed", contacts → "contacts:changed".
//!
//! The channels of the mail engine (mail:*, cache:*, contacts:*, crypto:* …)
//! are implemented in their own modules; `dispatch` routes them there.

use crate::error::{ApiError, ApiResult};
use crate::json::{self, s};
use crate::state::App;
use crate::windows;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

/// Who called and with what: handed to every channel's function.
pub struct Ctx {
    pub app: AppHandle,
    pub window: WebviewWindow,
    pub args: Vec<Value>,
}

impl Ctx {
    /// Argument `i` (Null when missing).
    pub fn arg(&self, i: usize) -> &Value {
        self.args.get(i).unwrap_or(&Value::Null)
    }
    /// Argument `i` as string ("" when missing or no string).
    pub fn str(&self, i: usize) -> String {
        match self.arg(i) {
            Value::String(v) => v.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }
    pub fn state(&self) -> tauri::State<'_, App> {
        self.app.state::<App>()
    }
    /// Label of the calling window.
    pub fn label(&self) -> &str {
        self.window.label()
    }
    /// Send an event to the calling window.
    pub fn emit(&self, event: &str, payload: Value) {
        let _ = self.window.emit_to(self.window.label(), event, payload);
    }
}

/// Channels after which the other main windows reload settings and accounts.
const CHANGES_SETTINGS: [&str; 15] = [
    "settings:save", "accounts:save", "accounts:delete", "accounts:setGroups", "accounts:reorder",
    "accounts:importThunderbird", "backup:import", "masked:create", "masked:setState", "spell:set",
    "mail:createFolder", "mail:renameFolder", "mail:deleteFolder", "pst:import", "mail:setOfflineFolder",
];
/// Channels after which the other windows reload the contacts.
const CHANGES_CONTACTS: [&str; 10] = [
    "contacts:save", "contacts:delete", "contacts:add", "contacts:import", "contacts:fromAccount", "contacts:sync",
    "contacts:merge", "contacts:link", "contacts:unlink", "contacts:syncLinks",
];
/// Contact channels that synchronise the linked address books themselves.
const LINK_CHANNELS: [&str; 3] = ["contacts:link", "contacts:unlink", "contacts:syncLinks"];
/// Channels after which the other windows reload the message list.
const CHANGES_MAIL: [&str; 12] = [
    "mail:flags", "mail:tags", "mail:move", "mail:delete", "mail:spam", "mail:notSpam", "mail:restore",
    "mail:importMessages", "mail:importDropped", "rules:apply", "mail:cleanup", "mail:emptyTrash",
];

/// The command behind `window.mails` (see the module documentation).
#[tauri::command]
pub async fn api(app: AppHandle, window: WebviewWindow, channel: String, args: Vec<Value>) -> Result<Value, ApiError> {
    let label = window.label().to_string();
    // The portable start window may only ask for its two channels, the
    // other windows never for these.
    let start_channel = channel == "portable:state" || channel == "portable:submit";
    // Print windows (print.rs) only fetch their page and report it ready.
    let print_channel = channel.starts_with("print:");
    if (label == "portable") != start_channel || label.starts_with("print-") != print_channel {
        return Err(ApiError::msg("Not allowed"));
    }
    let ctx = Ctx { app: app.clone(), window, args };
    let result = dispatch(&ctx, &channel).await;
    if result.is_ok() {
        if CHANGES_SETTINGS.contains(&channel.as_str()) {
            windows::to_others(&app, &label, "state:changed", Value::Null);
        } else if CHANGES_MAIL.contains(&channel.as_str()) {
            windows::to_others(&app, &label, "mail:changed", json!({ "accountId": ctx.arg(0), "fromWindow": true }));
        } else if CHANGES_CONTACTS.contains(&channel.as_str()) {
            windows::to_others(&app, &label, "contacts:changed", Value::Null);
            if !LINK_CHANNELS.contains(&channel.as_str()) {
                crate::contacts::sync_links_soon(&app);
            }
        }
    }
    result
}

/// Files dropped onto a window: the bytes arrive as raw request body, the
/// name in the header "x-file-name". They are kept in a private temporary
/// folder; the answer is their path there (see bridge.js storeFiles).
#[tauri::command]
pub async fn store_file(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<String, ApiError> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err(ApiError::msg("No file data"));
    };
    let name = request
        .headers()
        .get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .map(|v| url::form_urlencoded::parse(format!("n={v}").as_bytes()).next().map(|(_, n)| n.to_string()).unwrap_or_default())
        .unwrap_or_default();
    let name = crate::files::safe_file_name(if name.is_empty() { "file" } else { &name });
    let dir = app.state::<App>().fresh_temp_dir()?;
    let path = dir.join(name);
    std::fs::write(&path, bytes)?;
    app.state::<App>().allow_path(&path);
    Ok(path.to_string_lossy().into_owned())
}

/// Route a channel to its function.
async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult {
    let state = ctx.state();
    match channel {
        /* ---- program ---- */
        "app:info" => Ok(app_info(ctx)),
        "app:platform" => Ok(json!(platform())),
        "app:guessProvider" => Ok(crate::providers::guess(&ctx.str(0))),
        "app:discoverAccount" => crate::autoconfig::discover(&ctx.str(0)).await,
        "app:setDefaultMail" => Ok(json!(crate::system::set_default_mail(&ctx.app))),
        "app:pendingMailto" => Ok(state.pending_mailto.lock().take().unwrap_or(Value::Null)),
        "app:badge" => {
            #[cfg(desktop)]
            {
                let n = ctx.arg(0).as_u64().unwrap_or(0).min(100_000) as u32;
                crate::tray::set_unread(&ctx.app, n, ctx.arg(1).as_str());
            }
            Ok(Value::Null)
        }
        "app:notify" => {
            crate::system::notify(&ctx.app, &s(ctx.arg(0), 300), &s(ctx.arg(1), 1000));
            Ok(Value::Null)
        }
        "app:openExternal" => {
            let url = ctx.str(0);
            if url.to_ascii_lowercase().starts_with("http") {
                crate::open_url(&ctx.app, &url)?;
            }
            Ok(Value::Null)
        }
        "app:openLink" => {
            crate::system::open_link(ctx, &ctx.str(0)).await;
            Ok(Value::Null)
        }
        "clipboard:write" => {
            use tauri_plugin_clipboard_manager::ClipboardExt;
            let text = json::truncate(&ctx.str(0), 10_000);
            ctx.app.clipboard().write_text(text).map_err(|e| ApiError::msg(e.to_string()))?;
            Ok(json!(true))
        }

        /* ---- portable mode ---- */
        "portable:state" => Ok(portable_state(ctx)),
        "portable:submit" => Ok(portable_submit(ctx)),
        "portable:changePassword" => {
            let p = state.portable.as_ref().ok_or_else(|| ApiError::new("Not in portable mode", "PORTABLE_LOCKED"))?;
            let converted = p.change_password(&ctx.str(0))?;
            state.store()?.reload();
            crate::keystore::reset(&ctx.app);
            Ok(json!({ "converted": converted }))
        }

        /* ---- settings and accounts ---- */
        "settings:get" => Ok(state.store()?.settings()),
        "settings:save" => {
            let store = state.store()?;
            let before = store.settings();
            let saved = store.save_settings(ctx.arg(0))?;
            settings_changed(&ctx.app, &before, &saved);
            Ok(saved)
        }
        "accounts:list" => Ok(state.store()?.list_accounts()),
        "accounts:save" => {
            let store = state.store()?;
            let id_before = ctx.arg(0)["id"].as_str().map(String::from);
            let before = id_before.as_deref().and_then(|id| {
                store.list_accounts().as_array().and_then(|l| l.iter().find(|a| a["id"] == id).cloned())
            });
            let id = store.save_account(ctx.arg(0))?;
            crate::mail::account_saved(&ctx.app, before.as_ref(), &id).await;
            Ok(json!(id))
        }
        "accounts:delete" => {
            let id = ctx.str(0);
            crate::mail::account_deleted(&ctx.app, &id).await;
            state.store()?.delete_account(&id)?;
            Ok(Value::Null)
        }
        "accounts:setGroups" => {
            state.store()?.set_account_groups(ctx.arg(0))?;
            Ok(Value::Null)
        }
        "accounts:reorder" => {
            state.store()?.reorder_accounts(ctx.arg(0))?;
            Ok(Value::Null)
        }
        "accounts:oauth" => crate::oauth::sign_in_for_account(ctx, &ctx.str(0), &ctx.str(1), &ctx.str(2)).await,

        /* ---- notes closed until restart ---- */
        "notes:hidden" => Ok(json!(state.hidden_notes.lock().iter().cloned().collect::<Vec<_>>())),
        "notes:hide" => {
            let key = ctx.str(0);
            if key.is_empty() || key.chars().count() > 1100 {
                return Ok(json!(false));
            }
            state.hide_note(&key);
            Ok(json!(true))
        }
        "notes:clear" => {
            let prefix = ctx.str(0);
            if prefix.is_empty() {
                return Ok(json!(false));
            }
            state.hidden_notes.lock().retain(|k| !k.starts_with(&prefix));
            Ok(json!(true))
        }

        /* ---- windows ---- */
        "window:openMessage" => {
            windows::open_message(&ctx.app, &ctx.str(0), &ctx.str(1), ctx.arg(2), None).map_err(|e| ApiError::msg(e.to_string()))?;
            Ok(Value::Null)
        }
        "window:compose" => {
            let sel = ctx.arg(4);
            let selection = if sel["text"].is_string() {
                json!({ "html": s(&sel["html"], 2_000_000), "text": s(&sel["text"], 1_000_000) })
            } else {
                Value::Null
            };
            if let Some(w) = windows::show_main(&ctx.app) {
                let _ = w.emit_to(
                    w.label(),
                    "composeFor",
                    json!({ "kind": ctx.arg(0), "accountId": ctx.arg(1), "folder": ctx.arg(2), "uid": ctx.arg(3), "selection": selection }),
                );
            }
            Ok(Value::Null)
        }
        "window:openMain" => {
            let view = ctx.arg(0);
            let ok = view["type"].as_str().is_some_and(|t| ["folder", "unified", "smart"].contains(&t));
            windows::open_main(&ctx.app, ok.then_some(view)).map_err(|e| ApiError::msg(e.to_string()))?;
            Ok(json!(true))
        }

        /* ---- backup ---- */
        "backup:export" => {
            let day = chrono::Local::now().format("%Y-%m-%d").to_string();
            let name = format!("Mails-{day}.mails-backup.json");
            let Some(file) = crate::system::save_dialog(ctx, &name, Some(("Mails", &["json"]))).await else {
                return Ok(json!(false));
            };
            let backup = state.store()?.export_backup(&state.version);
            crate::store::write_atomic(&file, &serde_json::to_vec_pretty(&backup)?)?;
            Ok(json!(true))
        }
        "backup:import" => {
            let Some(file) = crate::system::open_dialog(ctx, Some(("Mails", &["json"]))).await else {
                return Ok(Value::Null);
            };
            let backup: Value = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
            let store = state.store()?;
            let before = store.settings();
            let result = store.import_backup(&backup)?;
            settings_changed(&ctx.app, &before, &store.settings());
            Ok(result)
        }

        /* ---- files ---- */
        "dialog:pickFiles" => {
            let files = crate::system::open_dialog_many(ctx, None).await;
            Ok(json!(files.iter().filter_map(|p| crate::files::info(&ctx.app, p)).collect::<Vec<_>>()))
        }
        "dialog:pickImages" => {
            let files = crate::system::open_dialog_many(ctx, Some(("Images", &crate::files::IMAGE_EXTENSIONS))).await;
            Ok(json!(files.iter().filter_map(|p| crate::files::image_data_url(p)).collect::<Vec<_>>()))
        }
        "files:info" => {
            let list: Vec<Value> = json::arr(ctx.arg(0))
                .iter()
                .filter_map(|p| p.as_str())
                .filter(|p| state.path_allowed(Path::new(p)))
                .filter_map(|p| crate::files::info(&ctx.app, &PathBuf::from(p)))
                .collect();
            Ok(json!(list))
        }

        /* ---- spelling ---- */
        "spell:languages" => Ok(crate::system::spell_languages(&ctx.app)),
        "spell:set" => {
            let store = state.store()?;
            let langs = if ctx.arg(0).is_array() { ctx.arg(0).clone() } else { json!([]) };
            store.save_settings(&json!({ "spellLanguages": langs }))?;
            crate::system::apply_spell_languages(&ctx.app);
            Ok(crate::system::spell_languages(&ctx.app))
        }

        /* ---- updates ---- */
        "update:check" => {
            crate::updater::check_now(&ctx.app, true);
            Ok(Value::Null)
        }
        "update:download" => {
            crate::updater::download(&ctx.app);
            Ok(Value::Null)
        }
        "update:install" => {
            crate::updater::install(&ctx.app);
            Ok(Value::Null)
        }

        /* ---- printing, dragging messages out ---- */
        "print:document" => Ok(crate::print::document(ctx.label())),
        "print:ready" => {
            crate::print::ready(&ctx.app, ctx.label());
            Ok(Value::Null)
        }
        "mail:print" => crate::print::print_page(ctx, &ctx.str(0), ctx.str(1) == "pdf", &ctx.str(2)).await,
        "drag:messages" => crate::mail::drag_messages(ctx).await,

        /* ---- everything else belongs to the mail engine ---- */
        c if c.starts_with("filelink:") => crate::filelink::dispatch(ctx, c).await,
        c if c.starts_with("schedule:") => crate::scheduler::dispatch(ctx, c).await,
        c if c.starts_with("pst:") => crate::mail::pst::dispatch(ctx, c).await,
        c if c.starts_with("syssearch:") => crate::sysindex::dispatch(ctx, c).await,
        c if c.starts_with("contacts:") => crate::contacts::dispatch(ctx, c).await,
        c if c.starts_with("crypto:") => crate::crypto::dispatch(ctx, c).await,
        _ => crate::mail::dispatch(ctx, channel).await,
    }
}

/// After the settings changed: theme, menu, tray, search files, watchers.
pub fn settings_changed(app: &AppHandle, before: &Value, after: &Value) {
    crate::apply_theme(app, after);
    #[cfg(desktop)]
    {
        crate::menu::refresh(app);
        crate::tray::refresh(app, after["showTray"] != false);
    }
    if before["systemSearch"] != after["systemSearch"] || before["offlineCache"] != after["offlineCache"] {
        crate::sysindex::update_soon(app);
    }
    if before["spellLanguages"] != after["spellLanguages"] {
        crate::system::apply_spell_languages(app);
    }
    crate::mail::settings_changed(app);
}

/// Name of the operating system as the interface knows it (CSS class,
/// keyboard symbols): darwin, win32, linux, ios, android.
pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        "linux"
    }
}

fn app_info(ctx: &Ctx) -> Value {
    let state = ctx.state();
    json!({
        "version": state.version,
        "platform": platform(),
        "mobile": cfg!(mobile),
        "encryption": state.secrets.available(),
        "locale": crate::i18n::system_locale(),
        "providers": crate::providers::list(),
        "builtIn": crate::oauth::built_in_clients(),
        "defaultMail": crate::system::is_default_mail(&ctx.app),
        "portable": state.portable.as_ref().map(|p| json!({ "dir": p.dir().to_string_lossy(), "password": p.has_password() }))
    })
}

/* ------------------------------------------------------------------ */
/* Portable start window                                               */
/* ------------------------------------------------------------------ */

/// Open the start window of the portable mode (master password).
pub fn open_portable_window(app: &AppHandle) {
    let builder = tauri::WebviewWindowBuilder::new(app, "portable", tauri::WebviewUrl::App("portable.html".into()));
    #[cfg(desktop)]
    let builder = builder
        .title(windows::TITLE)
        .inner_size(460.0, 520.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center();
    match builder.build() {
        Ok(win) => {
            let handle = app.clone();
            win.on_window_event(move |e| {
                if let tauri::WindowEvent::Destroyed = e {
                    // Closed without unlocking: end the program.
                    let unlocked = handle.state::<App>().portable.as_ref().is_some_and(|p| p.unlocked());
                    if !unlocked {
                        handle.exit(0);
                    }
                }
            });
        }
        Err(e) => log::error!("portable window: {e}"),
    }
}

fn portable_state(ctx: &Ctx) -> Value {
    let state = ctx.state();
    let Some(p) = &state.portable else { return Value::Null };
    // Language: the setting of the data here, else of the installed copy.
    let read_lang = |dir: &Path| -> Option<String> {
        let raw: Value = serde_json::from_slice(&std::fs::read(dir.join(crate::store::DATA_FILE)).ok()?).ok()?;
        raw["settings"]["language"].as_str().map(String::from)
    };
    let installed = p.installed_data(&state.default_data_dir);
    let lang = read_lang(p.dir()).or_else(|| installed.as_deref().and_then(read_lang)).unwrap_or_else(|| "auto".into());
    json!({
        "needs": p.needs().as_str(),
        "language": crate::i18n::resolve(&lang, &crate::i18n::system_locale()),
        "dir": p.dir().to_string_lossy(),
        "installed": installed.is_some(),
        "keyStore": cfg!(desktop)
    })
}

fn portable_submit(ctx: &Ctx) -> Value {
    let state = ctx.state();
    let Some(p) = &state.portable else { return json!({ "ok": false }) };
    let req = ctx.arg(0);
    let password = s(&req["password"], 1000);
    let result: ApiResult<bool> = (|| match req["mode"].as_str() {
        Some("unlock") => p.unlock(&password),
        Some("create") => {
            p.create(&password)?;
            if req["takeOver"] == true
                && let Some(from) = p.installed_data(&state.default_data_dir) {
                    p.take_over(&from)?;
                }
            Ok(true)
        }
        Some("forget") => {
            p.forget(&password)?;
            Ok(true)
        }
        _ => Ok(false),
    })();
    match result {
        Ok(true) => {
            if let Ok(store) = state.store() {
                store.reload();
            }
            let app = ctx.app.clone();
            let handle = ctx.app.clone();
            let win = ctx.window.clone();
            // Open the main window first, then close this one (closing it
            // without unlocking ends the program).
            let _ = handle.run_on_main_thread(move || {
                crate::after_unlock(&app);
                let _ = win.destroy();
            });
            json!({ "ok": true })
        }
        Ok(false) if req["mode"] == "unlock" => json!({ "ok": false, "error": "wrong" }),
        Ok(false) => json!({ "ok": false }),
        Err(e) => json!({ "ok": false, "error": "failed", "detail": e.message }),
    }
}

/* ------------------------------------------------------------------ */
/* mailto:, .eml files, deep links                                     */
/* ------------------------------------------------------------------ */

/// Fields of a mailto: link: {to, cc, bcc, subject, body}.
pub fn parse_mailto(url: &str) -> Option<Value> {
    if !url.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
        return None;
    }
    let rest = &url[7..];
    // "+" stays a plus sign (it is part of many addresses).
    let dec = |v: &str| -> String {
        let v = v.replace('+', "%2B");
        percent_decode(&v)
    };
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut out = json!({ "to": dec(addr), "cc": "", "bcc": "", "subject": "", "body": "" });
    if !query.is_empty() {
        for pair in query.split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = dec(k).to_lowercase();
            let value = dec(v);
            match key.as_str() {
                "to" | "cc" | "bcc" => {
                    let now = out[&key].as_str().unwrap_or_default().to_string();
                    out[&key] = json!([now, value].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(", "));
                }
                "subject" | "body" => out[&key] = json!(value),
                _ => {}
            }
        }
    }
    let body = out["body"].as_str().unwrap_or_default().replace("\r\n", "\n");
    out["body"] = json!(body);
    Some(out)
}

/// Decode %XX sequences (invalid ones stay as they are).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// An .eml file opened with the program: shown in a message window.
pub fn open_eml_file(app: &AppHandle, file: PathBuf) {
    crate::mail::open_eml_file(app, file);
}

/// Other links opened with the program (OAuth sign-in on mobile).
pub fn handle_deep_link(app: &AppHandle, url: &str) {
    crate::oauth::deep_link(app, url);
}

/* ------------------------------------------------------------------ */
/* Background work                                                     */
/* ------------------------------------------------------------------ */

/// Start the background services once the data is available.
pub fn start_background(app: &AppHandle) {
    crate::mail::start(app);
    crate::system::apply_spell_languages(app);
}

/// Before the program ends: messages held for "Undo send" go out first.
/// Returns true when the end has to wait for that.
pub fn flush_before_exit(app: &AppHandle) -> bool {
    crate::scheduler::flush_before_exit(app)
}

/// The program ends: stop connections, remove temporary files.
pub fn shutdown(app: &AppHandle) {
    crate::mail::shutdown(app);
    let _ = std::fs::remove_dir_all(&app.state::<App>().temp_dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailto() {
        let m = parse_mailto("mailto:a@b.de?cc=c@d.de&subject=Hallo%20Welt&body=Zeile1%0D%0AZeile2&to=x@y.z").unwrap();
        assert_eq!(m["to"], "a@b.de, x@y.z");
        assert_eq!(m["cc"], "c@d.de");
        assert_eq!(m["subject"], "Hallo Welt");
        assert_eq!(m["body"], "Zeile1\nZeile2");
        assert_eq!(parse_mailto("MAILTO:a+b@c.de").unwrap()["to"], "a+b@c.de");
        assert!(parse_mailto("http://x").is_none());
        assert_eq!(percent_decode("%zz%41"), "%zzA");
    }
}
