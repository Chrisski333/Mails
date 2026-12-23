//! Messages in the system search: Spotlight on macOS, Windows Search, and
//! the desktop search of Linux desktops (GNOME Tracker / Localsearch, KDE
//! Baloo).
//!
//! How it works: the system searches index files, not databases of other
//! programs. When the user switches this on, Mails keeps a folder with one
//! small .eml file per message of its offline cache: sender, recipients,
//! subject, date and the text of the message - no attachments, no
//! pictures, no HTML. Every system search can read .eml files. The file
//! name is the subject, so the hits are easy to tell apart.
//!
//! Opening a hit: each file carries the header X-Mails-Ref (account, folder
//! and id of the message). Mails is registered for .eml files; when it opens
//! such a file, it shows the message from the account itself (see
//! `mail::service::open_file`), so replying, moving and deleting work as
//! usual. Other mail programs simply show the copy.
//!
//! Privacy: the text of the messages lies unencrypted in that folder (like
//! in the cache, but in a place the system search reads). That is why it
//! is off by default and the settings say so; switching it off removes the
//! files again. Trash and junk are never indexed.
//!
//! A manifest (index.json) remembers which files Mails wrote, so only
//! changed messages are written again and only own files are ever deleted.

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::raw::Raw;
use mail_builder::headers::text::Text;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Manager};

/// Most messages in the index (the newest ones of the cache).
const MAX_MESSAGES: usize = 50_000;
/// Characters of text per message file.
const MAX_TEXT: usize = 100 * 1024;
const MANIFEST: &str = "index.json";
const README: &str = "README.txt";
/// Header that leads back to the message in Mails.
pub const REF_HEADER: &str = "X-Mails-Ref";

const README_TEXT: &str = "AUTEVICO Bureau Mails - messages for the system search

This folder is created by Mails when \"Find messages with the system search\"
is switched on in its settings. It holds a copy of the text of the messages in
the Mails offline cache (no attachments), so that Spotlight, Windows Search or
the desktop search can find them. Opening a file with Mails shows the message
in Mails.

Mails updates and removes these files itself. Switching the option off
deletes them. Do not store other files here.
";

/// The folder of the index files.
pub fn dir(app: &AppHandle) -> Option<PathBuf> {
    let p = app.path();
    if cfg!(target_os = "macos") {
        p.app_data_dir().ok().map(|d| d.join("Spotlight"))
    } else if cfg!(windows) {
        p.home_dir().ok().map(|d| d.join("Mails Search"))
    } else {
        p.document_dir().or_else(|_| p.home_dir()).ok().map(|d| d.join("Mails Search"))
    }
}

/// Value of X-Mails-Ref: account, folder and uid as base64url JSON.
pub fn encode_ref(account: &str, folder: &str, uid: &Value) -> String {
    B64URL.encode(json!({ "a": account, "f": folder, "u": uid }).to_string())
}

/// X-Mails-Ref of a message source: (account, folder, uid).
pub fn ref_of(raw: &[u8]) -> Option<(String, String, Value)> {
    let head = crate::mail::mime::header_block(&raw[..raw.len().min(64 * 1024)]);
    let head = String::from_utf8_lossy(head);
    let prefix = format!("{}:", REF_HEADER.to_ascii_lowercase());
    let start = head.lines().position(|l| l.to_ascii_lowercase().starts_with(&prefix))?;
    // The value may be folded onto the next line (by other programs).
    let mut value: String = head.lines().nth(start)?[prefix.len()..].trim().to_string();
    for l in head.lines().skip(start + 1).take_while(|l| l.starts_with([' ', '\t'])) {
        value.push_str(l.trim());
    }
    let o: Value = serde_json::from_slice(&B64URL.decode(value.trim_end_matches('=')).ok()?).ok()?;
    let (a, f, u) = (o["a"].as_str()?, o["f"].as_str()?, &o["u"]);
    (u.is_string() || u.is_number()).then(|| (a.to_string(), f.to_string(), u.clone()))
}

struct Row {
    account: String,
    folder: String,
    uid: Value,
    summary: Value,
    body: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The index file of one message.
fn build_file(r: &Row) -> ApiResult<Vec<u8>> {
    let s = &r.summary;
    let addr = |a: &Value| {
        let address = a["address"].as_str().unwrap_or_default();
        (!address.is_empty()).then(|| Address::new_address(a["name"].as_str().filter(|n| !n.is_empty()).map(str::to_string), address.to_string()))
    };
    let date = chrono::DateTime::parse_from_rfc3339(s["date"].as_str().unwrap_or_default()).map(|d| d.timestamp()).unwrap_or_else(|_| chrono::Utc::now().timestamp());
    let mut b = MessageBuilder::new()
        .subject(Text::new(s["subject"].as_str().unwrap_or_default().to_string()))
        .date(mail_builder::headers::date::Date::new(date))
        .header(REF_HEADER, Raw::new(encode_ref(&r.account, &r.folder, &r.uid)))
        .text_body(r.body.chars().take(MAX_TEXT).collect::<String>());
    if let Some(f) = addr(&s["from"]) {
        b = b.from(f);
    }
    let to: Vec<Address> = s["to"].as_array().into_iter().flatten().filter_map(addr).collect();
    if !to.is_empty() {
        b = b.to(Address::new_list(to));
    }
    if let Some(id) = s["messageId"].as_str().filter(|i| !i.is_empty()) {
        b = b.message_id(id.trim_matches(['<', '>']).to_string());
    }
    b.write_to_vec().map_err(|e| ApiError::msg(e.to_string()))
}

/// File name of a message: its subject and a short hash of its identity.
fn file_name_of(r: &Row) -> String {
    let hash = hex(&Sha256::digest(format!("{}\n{}\n{}", r.account, r.folder, r.uid).as_bytes())[..5]);
    let subject = r.summary["subject"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    let subject: String = crate::files::safe_file_name_or(&subject, "Message").chars().take(80).collect();
    let subject = Some(subject.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Message".into());
    format!("{subject} [{hash}].eml")
}

/// What makes a file outdated: anything shown in it.
fn stamp_of(r: &Row) -> String {
    let s = &r.summary;
    let head: String = r.body.chars().take(2000).collect();
    let key = json!([s["subject"], s["from"], s["to"], s["date"], s["messageId"], r.body.len(), head]);
    hex(&Sha256::digest(key.to_string().as_bytes())[..8])
}

fn read_manifest(dir: &Path) -> Map<String, Value> {
    std::fs::read(dir.join(MANIFEST))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["files"].as_object().cloned())
        .unwrap_or_default()
}

/// A plain file name in the folder (no path, no tricks)?
fn plain_name(name: &str) -> bool {
    name.ends_with(".eml") && !name.starts_with('.') && Path::new(name).file_name().is_some_and(|f| f == name)
}

fn write_private(file: &Path, data: &[u8]) -> ApiResult<()> {
    crate::store::write_atomic(file, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Remove everything Mails wrote into the folder, and the folder when empty.
pub fn clear(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }
    let mut removed = 0;
    for name in read_manifest(dir).keys() {
        if plain_name(name) && std::fs::remove_file(dir.join(name)).is_ok() {
            removed += 1;
        }
    }
    for f in [MANIFEST, README] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    let _ = std::fs::remove_dir(dir); // only when empty
    removed
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Bring the folder up to date with the cache, or remove it when the
/// option (or the cache) is off.
pub async fn update(app: &AppHandle) -> ApiResult<Value> {
    let Some(dir) = dir(app) else { return Ok(Value::Null) };
    let settings = crate::mail::service::settings(app);
    if settings["systemSearch"] != true || settings["offlineCache"] == false {
        if dir.exists() {
            tokio::task::spawn_blocking(move || clear(&dir)).await.ok();
        }
        return Ok(Value::Null);
    }
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Ok(Value::Null);
    }
    let result = async {
        // Trash and junk are never offered to the system search.
        let mut accounts = Vec::new();
        let list = crate::mail::service::store(app)?.list_accounts();
        for a in list.as_array().into_iter().flatten() {
            let id = a["id"].as_str().unwrap_or_default().to_string();
            let folders = crate::mail::service::cached_folders(app, &id).await.unwrap_or(Value::Null);
            let exclude: Vec<String> = folders
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["role"] == "trash" || f["role"] == "junk")
                .filter_map(|f| f["path"].as_str().map(str::to_string))
                .collect();
            accounts.push((id, exclude));
        }
        let ids = crate::mail::cache::run(Vec::new(), move |c| c.index_ids(&accounts, MAX_MESSAGES)).await;
        std::fs::create_dir_all(&dir)?;
        let old = read_manifest(&dir);
        let mut files = Map::new();
        let mut written = 0usize;
        for chunk in ids.chunks(200) {
            let chunk = chunk.to_vec();
            let rows = crate::mail::cache::run(Vec::new(), move |c| Ok(chunk.iter().filter_map(|id| c.index_row(*id).ok().flatten()).collect::<Vec<_>>())).await;
            for (account, folder, uid, summary, body) in rows {
                let (Ok(uid), Ok(summary)) = (serde_json::from_str(&uid), serde_json::from_str(&summary)) else { continue };
                let row = Row { account, folder, uid, summary, body };
                let name = file_name_of(&row);
                if files.contains_key(&name) {
                    continue;
                }
                let stamp = stamp_of(&row);
                files.insert(name.clone(), json!(stamp));
                if old.get(&name).and_then(Value::as_str) == Some(stamp.as_str()) && dir.join(&name).exists() {
                    continue;
                }
                write_private(&dir.join(&name), &build_file(&row)?)?;
                written += 1;
            }
            tokio::task::yield_now().await;
        }
        // Remove the files of messages that left the cache (only own files).
        let mut removed = 0;
        for name in old.keys() {
            if !files.contains_key(name) && plain_name(name) && std::fs::remove_file(dir.join(name)).is_ok() {
                removed += 1;
            }
        }
        let total = files.len();
        write_private(&dir.join(MANIFEST), json!({ "version": 1, "files": files }).to_string().as_bytes())?;
        if !dir.join(README).exists() {
            write_private(&dir.join(README), README_TEXT.as_bytes())?;
        }
        Ok(json!({ "written": written, "removed": removed, "total": total }))
    }
    .await;
    RUNNING.store(false, Ordering::SeqCst);
    result
}

/// Update the index a little later (many changes come in bursts).
pub fn update_soon(app: &AppHandle) {
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        PENDING.store(false, Ordering::SeqCst);
        let _ = update(&app).await;
    });
}

/// The "syssearch:*" channels.
pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult<Value> {
    let dir = dir(&ctx.app);
    match channel {
        "syssearch:info" => Ok(json!({ "dir": dir.as_ref().map(|d| d.to_string_lossy().into_owned()), "exists": dir.as_ref().is_some_and(|d| d.exists()) })),
        "syssearch:update" => update(&ctx.app).await,
        "syssearch:open" => {
            let Some(dir) = dir.filter(|d| d.exists()) else { return Ok(json!(false)) };
            use tauri_plugin_opener::OpenerExt;
            Ok(json!(ctx.app.opener().open_path(dir.to_string_lossy(), None::<&str>).is_ok()))
        }
        _ => Err(ApiError::new(format!("Unknown channel {channel}"), "UNKNOWN_CHANNEL")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_and_ref() {
        let row = Row {
            account: "acc1".into(),
            folder: "INBOX/Work".into(),
            uid: json!(42),
            summary: json!({ "subject": "Hello / World", "from": { "name": "Anna", "address": "anna@example.org" }, "to": [], "date": "2024-01-02T03:04:05Z" }),
            body: "Text".into(),
        };
        let raw = build_file(&row).unwrap();
        assert_eq!(ref_of(&raw), Some(("acc1".into(), "INBOX/Work".into(), json!(42))));
        let name = file_name_of(&row);
        assert!(name.ends_with(".eml") && !name.contains('/'), "{name}");
        assert!(plain_name(&name));
        assert!(!plain_name("../x.eml"));
        assert_eq!(stamp_of(&row), stamp_of(&row));
    }
}
