//! Services of the operating system: file dialogs, message boxes,
//! notifications, opening links, the default mail program and the
//! spelling check.

use crate::api::Ctx;
use crate::i18n::{tr, tv};
#[cfg(target_os = "linux")]
use crate::state::App;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, FilePath, MessageDialogButtons, MessageDialogKind};

fn to_path(p: FilePath) -> Option<PathBuf> {
    p.into_path().ok()
}

/// "Save as" dialog; None when cancelled. The chosen path is allowed for
/// the rest of the run.
pub async fn save_dialog(ctx: &Ctx, name: &str, filter: Option<(&str, &[&str])>) -> Option<PathBuf> {
    let mut d = ctx.app.dialog().file().set_file_name(name);
    #[cfg(desktop)]
    {
        d = d.set_parent(&ctx.window);
    }
    if let Ok(dir) = ctx.app.path().document_dir() {
        d = d.set_directory(dir);
    }
    if let Some((label, ext)) = filter {
        d = d.add_filter(label, ext);
    }
    let path = tokio::task::spawn_blocking(move || d.blocking_save_file()).await.ok().flatten().and_then(to_path)?;
    ctx.state().allow_path(&path);
    Some(path)
}

/// "Save as" with the downloads folder as start (attachments).
pub async fn save_download_dialog(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    let mut d = ctx.app.dialog().file().set_file_name(name);
    #[cfg(desktop)]
    {
        d = d.set_parent(&ctx.window);
    }
    if let Ok(dir) = ctx.app.path().download_dir() {
        d = d.set_directory(dir);
    }
    tokio::task::spawn_blocking(move || d.blocking_save_file()).await.ok().flatten().and_then(to_path)
}

/// Choose one file; None when cancelled.
pub async fn open_dialog(ctx: &Ctx, filter: Option<(&str, &[&str])>) -> Option<PathBuf> {
    let mut d = ctx.app.dialog().file();
    #[cfg(desktop)]
    {
        d = d.set_parent(&ctx.window);
    }
    if let Some((label, ext)) = filter {
        d = d.add_filter(label, ext);
    }
    let path = tokio::task::spawn_blocking(move || d.blocking_pick_file()).await.ok().flatten().and_then(to_path)?;
    ctx.state().allow_path(&path);
    Some(path)
}

/// Choose several files (empty when cancelled).
pub async fn open_dialog_many(ctx: &Ctx, filter: Option<(&str, &[&str])>) -> Vec<PathBuf> {
    let mut d = ctx.app.dialog().file();
    #[cfg(desktop)]
    {
        d = d.set_parent(&ctx.window);
    }
    if let Some((label, ext)) = filter {
        d = d.add_filter(label, ext);
    }
    let paths: Vec<PathBuf> = tokio::task::spawn_blocking(move || d.blocking_pick_files())
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter_map(to_path)
        .collect();
    for p in &paths {
        ctx.state().allow_path(p);
    }
    paths
}

/// Choose a folder; None when cancelled.
#[cfg(desktop)]
pub async fn folder_dialog(ctx: &Ctx) -> Option<PathBuf> {
    let d = ctx.app.dialog().file().set_parent(&ctx.window);
    let path = tokio::task::spawn_blocking(move || d.blocking_pick_folder()).await.ok().flatten().and_then(to_path)?;
    ctx.state().allow_path(&path);
    Some(path)
}

/// Phones and tablets have no folder picker: the functions that need one
/// (save all attachments into a folder, import a folder) are not offered.
#[cfg(mobile)]
pub async fn folder_dialog(_ctx: &Ctx) -> Option<PathBuf> {
    None
}

/// Question with two buttons; true when the user chose `ok`.
pub async fn confirm(ctx: &Ctx, warning: bool, title: &str, text: &str, ok: &str, cancel: &str) -> bool {
    let mut d = ctx
        .app
        .dialog()
        .message(text)
        .title(title)
        .kind(if warning { MessageDialogKind::Warning } else { MessageDialogKind::Info })
        .buttons(MessageDialogButtons::OkCancelCustom(ok.to_string(), cancel.to_string()));
    #[cfg(desktop)]
    {
        d = d.parent(&ctx.window);
    }
    tokio::task::spawn_blocking(move || d.blocking_show()).await.unwrap_or(false)
}

/// Show a desktop notification. Every main window looks for new mail and
/// may ask for the same notification: the same text within 15 seconds is
/// shown only once.
pub fn notify(app: &AppHandle, title: &str, body: &str) {
    static RECENT: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
    let key = format!("{title}\n{body}");
    {
        let mut guard = RECENT.lock();
        let map = guard.get_or_insert_with(HashMap::new);
        map.retain(|_, at| at.elapsed() < Duration::from_secs(15));
        if map.contains_key(&key) {
            return;
        }
        map.insert(key, Instant::now());
    }
    use tauri_plugin_notification::NotificationExt;
    let _ = app.notification().builder().title(title).body(body).show();
}

/// A link clicked in a message: web links in the browser, mailto: in the
/// composer. Links render.js found suspicious arrive as
/// "mails-warn:?reason=…&shown=…&url=…" and are opened only after the user
/// confirmed a warning that names the real destination.
pub async fn open_link(ctx: &Ctx, url: &str) {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        crate::handle_mailto(&ctx.app, url);
        return;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let _ = crate::open_url(&ctx.app, url);
        return;
    }
    if !lower.starts_with("mails-warn:") {
        return;
    }
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or_default();
    let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    let target = params.get("url").cloned().unwrap_or_default();
    let Ok(parsed) = url::Url::parse(&target) else { return };
    if !matches!(parsed.scheme(), "http" | "https") {
        return;
    }
    let host = parsed.host_str().unwrap_or_default().to_string();
    let lang = ctx.state().language();
    let shown = params.get("shown").cloned().unwrap_or_default();
    let text = match params.get("reason").map(String::as_str) {
        Some("mismatch") => tv(&lang, "linkWarnMismatch", &[("shown", &shown), ("host", &host)]),
        Some("punycode") => tv(&lang, "linkWarnPunycode", &[("host", &host)]),
        Some("userinfo") => tv(&lang, "linkWarnUserinfo", &[("host", &host)]),
        _ => tv(&lang, "linkWarnIp", &[("host", &host)]),
    };
    let ok = confirm(ctx, true, &tr(&lang, "linkWarnTitle"), &format!("{text}\n\n{target}"), &tr(&lang, "openLink"), &tr(&lang, "cancel")).await;
    if ok {
        let _ = crate::open_url(&ctx.app, &target);
    }
}

/* ------------------------------------------------------------------ */
/* Default mail program                                                */
/* ------------------------------------------------------------------ */

/// Is this program the handler of mailto: links?
pub fn is_default_mail(app: &AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        macos_default::is_default()
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        app.deep_link().is_registered("mailto").unwrap_or(false)
    }
    #[cfg(mobile)]
    {
        let _ = app;
        false
    }
}

/// Make this program the handler of mailto: links. Windows 10/11 only let
/// the user choose default apps: their settings page is opened.
pub fn set_default_mail(app: &AppHandle) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        macos_default::set_default();
    }
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        let _ = app.deep_link().register("mailto");
    }
    let ok = is_default_mail(app);
    #[cfg(target_os = "windows")]
    if !ok {
        use tauri_plugin_opener::OpenerExt;
        let _ = app.opener().open_url("ms-settings:defaultapps", None::<&str>);
    }
    ok
}

/// macOS: Launch Services decides which program opens mailto: links.
#[cfg(target_os = "macos")]
mod macos_default {
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};

    const BUNDLE_ID: &str = "com.autevico.bureau.mails";

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, bundle: CFStringRef) -> i32;
        fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
    }

    pub fn is_default() -> bool {
        let scheme = CFString::new("mailto");
        let r = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
        if r.is_null() {
            return false;
        }
        let id = unsafe { CFString::wrap_under_create_rule(r) };
        id.to_string().eq_ignore_ascii_case(BUNDLE_ID)
    }

    pub fn set_default() {
        let scheme = CFString::new("mailto");
        let id = CFString::new(BUNDLE_ID);
        unsafe { LSSetDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef(), id.as_concrete_TypeRef()) };
    }
}

/* ------------------------------------------------------------------ */
/* Spelling check                                                      */
/* ------------------------------------------------------------------ */

/// Languages the spelling check can use and the chosen ones. Only the
/// WebKitGTK web view (Linux) lets a program choose; Windows, macOS, iOS
/// and Android check in the languages set in the system.
pub fn spell_languages(app: &AppHandle) -> Value {
    #[cfg(target_os = "linux")]
    {
        let current = app.state::<App>().store().map(|s| s.settings()["spellLanguages"].clone()).unwrap_or(json!([]));
        json!({ "supported": true, "available": linux_dictionaries(), "current": current })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = app;
        json!({ "supported": false, "available": [], "current": [] })
    }
}

/// Dictionaries installed for Hunspell / Enchant ("de_DE" → "de-DE").
#[cfg(target_os = "linux")]
fn linux_dictionaries() -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for dir in ["/usr/share/hunspell", "/usr/share/myspell", "/usr/share/myspell/dicts"] {
        let Ok(rd) = std::fs::read_dir(dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(code) = name.strip_suffix(".dic")
                && code.len() <= 12 && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                    out.insert(code.replace('_', "-"));
                }
        }
    }
    out.into_iter().collect()
}

/// Switch the spelling check of every window to the chosen languages
/// (Linux); an empty choice follows the system language.
pub fn apply_spell_languages(app: &AppHandle) {
    #[cfg(target_os = "linux")]
    {
        let chosen: Vec<String> = app
            .state::<App>()
            .store()
            .map(|s| s.settings()["spellLanguages"].as_array().cloned().unwrap_or_default())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.replace('-', "_")))
            .collect();
        let langs = if chosen.is_empty() {
            let loc = crate::i18n::system_locale().replace('-', "_");
            vec![loc]
        } else {
            chosen
        };
        for (_, w) in app.webview_windows() {
            let langs = langs.clone();
            let _ = w.with_webview(move |wv| {
                use webkit2gtk::{WebContextExt, WebViewExt};
                if let Some(ctx) = wv.inner().context() {
                    let refs: Vec<&str> = langs.iter().map(String::as_str).collect();
                    ctx.set_spell_checking_enabled(true);
                    ctx.set_spell_checking_languages(&refs);
                }
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = app;
}
