//! POP3 accounts: a local message store.
//!
//! POP3 only offers the inbox, so messages are downloaded into
//! `<data>/cache/<accountId>/` (one .eml file per message plus index.json),
//! and all folders - Drafts, Sent, Junk, Trash and the user's own - exist
//! only on this device. Flags and tags are kept in the index.

use super::mime;
use super::search;
use crate::error::{ApiError, ApiResult};
use crate::state::App;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use tauri::{AppHandle, Manager};

/// Folders every POP3 account has.
const BUILTIN: [(&str, &str, &str); 5] = [
    ("INBOX", "Inbox", "inbox"),
    ("Drafts", "Drafts", "drafts"),
    ("Sent", "Sent", "sent"),
    ("Junk", "Junk", "junk"),
    ("Trash", "Trash", "trash"),
];

/// One lock per account: index changes never overlap.
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock_for(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    LOCKS.lock().entry(id.to_string()).or_default().clone()
}

/// Folder of an account's store. The id becomes a folder name, so it must
/// be a plain id - never a path such as "../x".
pub fn store_dir(app: &AppHandle, account_id: &str) -> ApiResult<PathBuf> {
    if !crate::json::valid_id_str(account_id) {
        return Err(ApiError::msg("Invalid account id"));
    }
    Ok(app.state::<App>().data_dir.join("cache").join(account_id))
}

fn dir(app: &AppHandle, id: &str) -> ApiResult<PathBuf> {
    let d = store_dir(app, id)?;
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

fn read_index(app: &AppHandle, id: &str) -> ApiResult<Value> {
    let path = dir(app, id)?.join("index.json");
    let mut v: Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({ "nextUid": 1, "messages": [], "folders": [] }));
    if !v["folders"].is_array() {
        v["folders"] = json!([]);
    }
    if !v["messages"].is_array() {
        v["messages"] = json!([]);
    }
    Ok(v)
}

fn write_index(app: &AppHandle, id: &str, index: &Value) -> ApiResult<()> {
    let path = dir(app, id)?.join("index.json");
    crate::store::write_atomic(&path, serde_json::to_vec(index)?.as_slice())?;
    Ok(())
}

fn eml(app: &AppHandle, id: &str, uid: u64) -> ApiResult<PathBuf> {
    Ok(dir(app, id)?.join(format!("{uid}.eml")))
}

fn uid_of(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// Store a message source in a folder and index it; returns its uid.
fn store_local(app: &AppHandle, id: &str, index: &mut Value, folder: &str, raw: &[u8], extra: Value) -> ApiResult<u64> {
    let p = mime::parse(raw);
    let uid = index["nextUid"].as_u64().unwrap_or(1);
    index["nextUid"] = json!(uid + 1);
    std::fs::write(eml(app, id, uid)?, raw)?;
    let mut m = p.summary();
    m["uid"] = json!(uid);
    m["folder"] = json!(folder);
    m["seen"] = json!(folder != "INBOX");
    m["flagged"] = json!(false);
    m["answered"] = json!(false);
    if let Value::Object(extra) = extra {
        for (k, v) in extra {
            m[k] = v;
        }
    }
    index["messages"].as_array_mut().expect("array").push(m);
    Ok(uid)
}

/// Download new messages from the POP3 server.
async fn sync(app: &AppHandle, account: &Value) -> ApiResult<()> {
    let id = account["id"].as_str().unwrap_or_default();
    let auth = super::conn::auth_for(app, account).await?;
    let mut pop = super::pop3::Pop3::connect(account, &auth).await?;
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let result = async {
        let mut index = read_index(app, id)?;
        let known: std::collections::HashSet<String> = index["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["popUid"].as_str().map(str::to_string))
            .collect();
        for (num, uid) in pop.uidl().await? {
            if known.contains(&uid) {
                continue;
            }
            let raw = pop.retr(num).await?;
            store_local(app, id, &mut index, "INBOX", &raw, json!({ "popUid": uid }))?;
            // Saved after every message: an interrupted download keeps what it got.
            write_index(app, id, &index)?;
            if crate::json::truthy(&account["deleteFromServer"]) {
                pop.dele(num).await?;
            }
        }
        Ok::<_, ApiError>(())
    }
    .await;
    pop.quit().await;
    result
}

pub async fn list_folders(app: &AppHandle, account: &Value) -> ApiResult<Vec<Value>> {
    let id = account["id"].as_str().unwrap_or_default();
    let index = read_index(app, id)?;
    let msgs = index["messages"].as_array().cloned().unwrap_or_default();
    let unseen = |p: &str| msgs.iter().filter(|m| m["folder"] == p && !crate::json::truthy(&m["seen"])).count();
    let mut own: Vec<String> = index["folders"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(str::to_string)).collect();
    own.sort();
    let mut out: Vec<Value> = BUILTIN
        .iter()
        .map(|(p, n, r)| json!({ "path": p, "name": n, "role": r, "depth": 0, "unseen": unseen(p), "delimiter": "/" }))
        .collect();
    for p in own {
        out.push(json!({
            "path": p, "name": p.rsplit('/').next().unwrap_or(&p), "role": "folder",
            "depth": p.matches('/').count(), "unseen": unseen(&p), "delimiter": "/"
        }));
    }
    Ok(out)
}

pub async fn list_messages(app: &AppHandle, account: &Value, folder: &str, page: u64, query: &str, page_size: Option<u64>) -> ApiResult<Value> {
    if folder == "INBOX" && page == 0 && query.is_empty() {
        sync(app, account).await?;
    }
    let id = account["id"].as_str().unwrap_or_default();
    let q = (!query.is_empty()).then(|| search::parse(query));
    let mut all: Vec<Value> = read_index(app, id)?["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m["folder"] == folder)
        .filter(|m| q.as_ref().is_none_or(|q| q.matches(m, None)))
        .collect();
    all.sort_by(|a, b| b["date"].as_str().unwrap_or_default().cmp(a["date"].as_str().unwrap_or_default()));
    let total = all.len();
    let messages = super::page_of(all, page, page_size);
    Ok(json!({ "total": total, "messages": messages }))
}

pub async fn raw_message(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<Vec<u8>> {
    let id = account["id"].as_str().unwrap_or_default();
    std::fs::read(eml(app, id, uid_of(uid))?).map_err(|_| ApiError::new("Message not found", "NOT_FOUND"))
}

/// Change one indexed message under the account's lock.
async fn update<T>(app: &AppHandle, id: &str, uid: u64, f: impl FnOnce(&mut Value) -> T) -> ApiResult<Option<T>> {
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    let out = index["messages"].as_array_mut().and_then(|l| l.iter_mut().find(|m| uid_of(&m["uid"]) == uid)).map(f);
    write_index(app, id, &index)?;
    Ok(out)
}

pub async fn set_flags(app: &AppHandle, account: &Value, uid: &Value, flags: &Value) -> ApiResult<()> {
    let id = account["id"].as_str().unwrap_or_default();
    update(app, id, uid_of(uid), |m| {
        for k in ["seen", "flagged", "answered"] {
            if !flags[k].is_null() {
                m[k] = json!(crate::json::truthy(&flags[k]));
            }
        }
    })
    .await?;
    Ok(())
}

/// Tags are kept in the index by keyword (POP3 cannot store them).
pub async fn set_tags(app: &AppHandle, account: &Value, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
    let id = account["id"].as_str().unwrap_or_default();
    let key = |t: &Value| t["keyword"].as_str().filter(|k| !k.is_empty()).or_else(|| t["name"].as_str()).unwrap_or_default().to_string();
    let drop: Vec<String> = remove
        .iter()
        .flat_map(|t| [t["keyword"].as_str(), t["name"].as_str()])
        .flatten()
        .map(str::to_lowercase)
        .collect();
    let tags = update(app, id, uid_of(uid), |m| {
        let mut list: Vec<String> = m["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_string))
            .filter(|x| !drop.contains(&x.to_lowercase()))
            .collect();
        for t in add {
            let k = key(t);
            if !k.is_empty() && !list.iter().any(|x| x.eq_ignore_ascii_case(&k)) {
                list.push(k);
            }
        }
        m["tags"] = json!(list);
        list
    })
    .await?;
    Ok(tags.unwrap_or_default())
}

/// Local messages keep their uid when moved.
pub async fn move_message(app: &AppHandle, account: &Value, uid: &Value, target: &str) -> ApiResult<Value> {
    let id = account["id"].as_str().unwrap_or_default();
    update(app, id, uid_of(uid), |m| m["folder"] = json!(target)).await?;
    Ok(json!(uid_of(uid)))
}

pub async fn expunge(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<()> {
    let id = account["id"].as_str().unwrap_or_default();
    let n = uid_of(uid);
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    if let Some(l) = index["messages"].as_array_mut() {
        l.retain(|m| uid_of(&m["uid"]) != n);
    }
    write_index(app, id, &index)?;
    let _ = std::fs::remove_file(eml(app, id, n)?);
    Ok(())
}

pub async fn append(app: &AppHandle, account: &Value, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let id = account["id"].as_str().unwrap_or_default();
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    let uid = store_local(
        app,
        id,
        &mut index,
        folder,
        raw,
        json!({ "seen": crate::json::truthy(&flags["seen"]), "flagged": crate::json::truthy(&flags["flagged"]) }),
    )?;
    write_index(app, id, &index)?;
    Ok(json!(uid))
}

pub async fn find_by_message_id(app: &AppHandle, account: &Value, folder: &str, message_id: &str) -> ApiResult<Value> {
    let id = account["id"].as_str().unwrap_or_default();
    let index = read_index(app, id)?;
    Ok(index["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["folder"] == folder && m["messageId"] == message_id)
        .map(|m| m["uid"].clone())
        .unwrap_or(Value::Null))
}

pub async fn create_folder(app: &AppHandle, account: &Value, parent: &str, name: &str) -> ApiResult<String> {
    let id = account["id"].as_str().unwrap_or_default();
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    let p = if parent.is_empty() { name.to_string() } else { format!("{parent}/{name}") };
    let exists = BUILTIN.iter().any(|(b, _, _)| *b == p) || index["folders"].as_array().is_some_and(|l| l.iter().any(|f| f == &p));
    if exists {
        return Err(ApiError::new("Folder exists", "FOLDER_EXISTS"));
    }
    index["folders"].as_array_mut().expect("array").push(json!(p));
    write_index(app, id, &index)?;
    Ok(p)
}

fn swap(p: &str, from: &str, to: &str) -> String {
    if p == from {
        to.to_string()
    } else if let Some(rest) = p.strip_prefix(&format!("{from}/")) {
        format!("{to}/{rest}")
    } else {
        p.to_string()
    }
}

pub async fn rename_folder(app: &AppHandle, account: &Value, path: &str, name: &str) -> ApiResult<String> {
    let id = account["id"].as_str().unwrap_or_default();
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    let target = match path.rfind('/') {
        Some(i) => format!("{}/{name}", &path[..i]),
        None => name.to_string(),
    };
    for f in index["folders"].as_array_mut().expect("array") {
        *f = json!(swap(f.as_str().unwrap_or_default(), path, &target));
    }
    for m in index["messages"].as_array_mut().expect("array") {
        m["folder"] = json!(swap(m["folder"].as_str().unwrap_or_default(), path, &target));
    }
    write_index(app, id, &index)?;
    Ok(target)
}

/// Delete a local folder; its messages (and those of subfolders) go to the trash.
pub async fn delete_folder(app: &AppHandle, account: &Value, path: &str) -> ApiResult<()> {
    let id = account["id"].as_str().unwrap_or_default();
    let lock = lock_for(id);
    let _g = lock.lock().await;
    let mut index = read_index(app, id)?;
    let inside = |p: &str| p == path || p.starts_with(&format!("{path}/"));
    index["folders"].as_array_mut().expect("array").retain(|f| !inside(f.as_str().unwrap_or_default()));
    for m in index["messages"].as_array_mut().expect("array") {
        if inside(m["folder"].as_str().unwrap_or_default()) {
            m["folder"] = json!("Trash");
        }
    }
    write_index(app, id, &index)
}

/// Delete local messages of a folder older than `days` days (0 = all).
pub async fn purge_older(app: &AppHandle, account: &Value, folder: &str, days: i64) -> ApiResult<usize> {
    let id = account["id"].as_str().unwrap_or_default();
    let limit = if days > 0 { crate::json::now_ms() - days * 86_400_000 } else { i64::MAX };
    let old: Vec<Value> = read_index(app, id)?["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["folder"] == folder && mime::ms_from_iso(m["date"].as_str().unwrap_or_default()) < limit)
        .map(|m| m["uid"].clone())
        .collect();
    for uid in &old {
        expunge(app, account, uid).await?;
    }
    Ok(old.len())
}

/// Check the incoming server (sign-in) and the outgoing server.
pub async fn test(app: &AppHandle, account: &Value) -> ApiResult<()> {
    let auth = super::conn::auth_for(app, account).await?;
    super::pop3::Pop3::connect(account, &auth).await?.quit().await;
    super::smtp::verify(app, account).await
}

/// Remove the local store of an account.
pub fn purge(app: &AppHandle, account_id: &str) {
    if let Ok(d) = store_dir(app, account_id) {
        let _ = std::fs::remove_dir_all(d);
    }
}
