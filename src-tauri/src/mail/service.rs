//! The mail service: what the windows ask for (mail:*, cache:*,
//! rules:apply) on top of the backends.
//!
//! * Every request names an account; `open` loads it (with its secret).
//! * Server errors are turned into explained errors (`explain`) the window
//!   shows in the user's language.
//! * The local cache (cache.rs) answers when the server cannot be
//!   reached, and is kept in step with every change.
//! * New messages of the inbox go through the rules (rules.rs) before the
//!   window sees them.
//! * Background work (cache filling, offline folders) runs per account,
//!   one job after the other, so it never competes with itself.

use super::backend::{Backend, Kind};
use super::cache;
use super::checks;
use super::compose;
use super::conn::is_offline;
use super::mime::{self, Addr};
use crate::error::{ApiError, ApiResult};
use crate::state::App;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// Folder of snoozed messages (created when needed).
pub const SNOOZE_FOLDER: &str = "Snoozed";
/// Pseudo account of .eml files opened with the program.
pub const FILE_ACCOUNT: &str = "@file";
/// Largest .eml file opened.
const MAX_FILE: u64 = 50 * 1024 * 1024;
/// Folder lists younger than this are trusted for role lookups.
const FOLDERS_FRESH: Duration = Duration::from_secs(10 * 60);
/// Messages downloaded in the background at most this big.
const PREFETCH_MAX: u64 = 10 * 1024 * 1024;
/// … and for folders kept offline.
const OFFLINE_MAX: u64 = 50 * 1024 * 1024;
/// Downloads per step.
const PREFETCH_CHUNK: usize = 50;
/// All folders are refreshed in the cache at most this often.
const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Offline folders are completed at most this often.
const OFFLINE_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Messages read for the attachment overview at most.
const ATTACHMENT_LIST_MAX: usize = 500;

#[derive(Default)]
struct State {
    known_folders: HashMap<String, (Instant, Vec<Value>)>,
    offline: HashSet<String>,
    offline_progress: HashMap<(String, String), Value>,
    last_sync: HashMap<String, Instant>,
    last_offline: HashMap<String, Instant>,
    files: HashMap<String, PathBuf>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
/// One queue of background jobs per account.
static QUEUES: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn queue(account: &str) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(QUEUES.lock().entry(account.to_string()).or_default())
}

/// Run a job in the background, after the account's earlier jobs.
fn background<F>(account: &str, job: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let q = queue(account);
    tauri::async_runtime::spawn(async move {
        let _turn = q.lock().await;
        job.await;
    });
}

/* ------------------------------------------------------------------ */
/* Accounts and errors                                                 */
/* ------------------------------------------------------------------ */

pub fn store(app: &AppHandle) -> ApiResult<Arc<crate::store::Store>> {
    app.state::<App>().store()
}

/// The account with its secret.
pub fn open(app: &AppHandle, id: &str) -> ApiResult<Value> {
    if id == FILE_ACCOUNT {
        return Err(ApiError::new("Not possible for a file.", "NOT_AVAILABLE"));
    }
    store(app)?.account(id)
}

pub fn settings(app: &AppHandle) -> Value {
    store(app).map(|s| s.settings()).unwrap_or(Value::Null)
}

/// An error the window can show: sign-in problems and connection
/// problems get a code with an explanation in the user's language.
pub fn explain(e: ApiError, account: &Value) -> ApiError {
    let email = account["email"].as_str().unwrap_or_default().to_string();
    let detail = e.vars.as_ref().and_then(|v| v.get("detail")).and_then(Value::as_str).unwrap_or_default().to_string();
    if detail.to_lowercase().contains("authenticated but not connected") || e.message.to_lowercase().contains("authenticated but not connected") {
        return ApiError::new(format!("Outlook.com accepted the sign-in for {email} but refused the mailbox connection."), "NOT_CONNECTED").var("email", email);
    }
    if e.code != "AUTH_FAILED" {
        return e;
    }
    let oauth = account["authType"] == "oauth2";
    if account["provider"] == "outlook" && !oauth {
        return ApiError::new(format!("Outlook.com rejected the password for {email}."), "OUTLOOK_PASSWORD").var("email", email);
    }
    let shown = if detail.is_empty() { String::new() } else { format!(" ({detail})") };
    let (text, code) = if oauth {
        (format!("Authentication failed for {email}{shown} – please sign in again."), "REAUTH")
    } else {
        (format!("Authentication failed for {email}{shown} – please check user name and password."), "AUTH")
    };
    ApiError::new(text, code).var("email", email).var("detail", shown)
}

fn offline_error() -> ApiError {
    ApiError::new("No connection - this message is not available offline.", "OFFLINE")
}

/// Is the cache used for this account? (Not for POP3: stored locally.)
pub fn cache_on(app: &AppHandle, account: &Value) -> bool {
    settings(app)["offlineCache"] != json!(false) && Kind::of(account) != Kind::Pop3
}

/// Remember whether an account's server can be reached; the windows show it.
fn set_offline(app: &AppHandle, id: &str, offline: bool) {
    let changed = {
        let mut s = STATE.lock();
        if offline { s.offline.insert(id.to_string()) } else { s.offline.remove(id) }
    };
    if changed {
        crate::windows::to_all(app, "mail:offline", json!({ "accountId": id, "offline": offline }));
    }
}

fn uid_key(uid: &Value) -> String {
    match uid {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/* ------------------------------------------------------------------ */
/* Folders                                                             */
/* ------------------------------------------------------------------ */

pub async fn list_folders(app: &AppHandle, id: &str) -> ApiResult<Vec<Value>> {
    let account = open(app, id)?;
    let use_cache = cache_on(app, &account);
    let mut folders = match Backend::new(app, &account).list_folders().await {
        Ok(f) => f,
        Err(e) => {
            if use_cache && is_offline(&e) {
                let id2 = id.to_string();
                if let Some(Value::Array(saved)) = cache::run(None, move |c| c.get_folders(&id2)).await {
                    set_offline(app, id, true);
                    return Ok(saved);
                }
            }
            return Err(explain(e, &account));
        }
    };
    set_offline(app, id, false);
    for f in &mut folders {
        if f["role"] == "folder" && f["depth"].as_u64().unwrap_or(0) == 0 && f["name"] == SNOOZE_FOLDER {
            f["role"] = json!("snoozed");
        }
    }
    STATE.lock().known_folders.insert(id.to_string(), (Instant::now(), folders.clone()));
    if use_cache {
        let (app2, id2, list) = (app.clone(), id.to_string(), folders.clone());
        background(id, async move {
            let paths: Vec<String> = list.iter().filter_map(|f| f["path"].as_str().map(str::to_string)).collect();
            let (a, l) = (id2.clone(), json!(list));
            cache::run((), move |c| {
                c.save_folders(&a, &l)?;
                c.prune_folders(&a, &paths)
            })
            .await;
            sync_folders(&app2, &id2, &list).await;
            sync_offline(&app2, &id2, Some(&list), false).await;
        });
    }
    Ok(folders)
}

/// A folder with a role ('inbox', 'trash', …).
pub async fn folder_by_role(app: &AppHandle, id: &str, role: &str) -> ApiResult<Option<String>> {
    let fresh = STATE
        .lock()
        .known_folders
        .get(id)
        .filter(|(at, _)| at.elapsed() < FOLDERS_FRESH)
        .and_then(|(_, f)| f.iter().find(|f| f["role"] == role).and_then(|f| f["path"].as_str().map(str::to_string)));
    if fresh.is_some() {
        return Ok(fresh);
    }
    Ok(list_folders(app, id).await?.iter().find(|f| f["role"] == role).and_then(|f| f["path"].as_str().map(str::to_string)))
}

fn forget_folders(id: &str) {
    STATE.lock().known_folders.remove(id);
}

pub async fn create_folder(app: &AppHandle, id: &str, parent: &str, name: &str) -> ApiResult<String> {
    let account = open(app, id)?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::msg("Invalid folder name"));
    }
    forget_folders(id);
    Backend::new(app, &account).create_folder(parent, name).await.map_err(|e| explain(e, &account))
}

pub async fn rename_folder(app: &AppHandle, id: &str, folder: &str, name: &str) -> ApiResult<String> {
    let account = open(app, id)?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::msg("Invalid folder name"));
    }
    let target = Backend::new(app, &account).rename_folder(folder, name).await.map_err(|e| explain(e, &account))?;
    let (a, f) = (id.to_string(), folder.to_string());
    cache::run((), move |c| c.remove_folder(&a, &f)).await;
    forget_folders(id);
    Ok(target)
}

pub async fn delete_folder(app: &AppHandle, id: &str, folder: &str) -> ApiResult<()> {
    let account = open(app, id)?;
    Backend::new(app, &account).delete_folder(folder).await.map_err(|e| explain(e, &account))?;
    let (a, f) = (id.to_string(), folder.to_string());
    cache::run((), move |c| c.remove_folder(&a, &f)).await;
    forget_folders(id);
    Ok(())
}

/// A top-level folder with this name (created when missing).
pub async fn ensure_folder(app: &AppHandle, id: &str, name: &str) -> ApiResult<String> {
    let folders = list_folders(app, id).await?;
    if let Some(f) = folders.iter().find(|f| f["depth"].as_u64().unwrap_or(0) == 0 && f["name"] == name) {
        return Ok(f["path"].as_str().unwrap_or_default().to_string());
    }
    create_folder(app, id, "", name).await
}

/* ------------------------------------------------------------------ */
/* Message lists                                                       */
/* ------------------------------------------------------------------ */

pub async fn list_messages(app: &AppHandle, id: &str, folder: &str, page: u64, query: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    let use_cache = cache_on(app, &account);
    let size = crate::store::page_size(&account);
    let mut res = match Backend::new(app, &account).list_messages(folder, page, query, size).await {
        Ok(r) => r,
        Err(e) => {
            if !use_cache || !is_offline(&e) {
                return Err(explain(e, &account));
            }
            set_offline(app, id, true);
            if !query.is_empty() {
                let found = if page == 0 { search_cache(vec![id.to_string()], query, Some(folder.to_string())).await } else { Vec::new() };
                return Ok(json!({ "total": found.len(), "messages": found, "offline": true }));
            }
            let (a, f) = (id.to_string(), folder.to_string());
            let empty = json!({ "total": 0, "messages": [] });
            let mut saved = if page > 0 && size.is_none() { empty.clone() } else { cache::run(empty.clone(), move |c| c.get_list(&a, &f, page, size)).await };
            saved["offline"] = json!(true);
            return Ok(saved);
        }
    };
    set_offline(app, id, false);
    if page == 0 && query.is_empty() {
        run_rules(app, &account, folder, &mut res, false).await;
    }
    if !use_cache {
        return Ok(res);
    }
    if !query.is_empty() {
        if page == 0 {
            // Messages the cache knows but the server search did not find
            // (servers search less thoroughly, e.g. not in the text).
            let known: HashSet<String> = res["messages"].as_array().into_iter().flatten().map(|m| uid_key(&m["uid"])).collect();
            let extra: Vec<Value> = search_cache(vec![id.to_string()], query, Some(folder.to_string()))
                .await
                .into_iter()
                .filter(|m| !known.contains(&uid_key(&m["uid"])))
                .collect();
            if !extra.is_empty() {
                let n = extra.len() as u64;
                let mut all = res["messages"].as_array().cloned().unwrap_or_default();
                all.extend(extra);
                all.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
                res["messages"] = json!(all);
                res["total"] = json!(res["total"].as_u64().unwrap_or(0) + n);
            }
        }
    } else {
        let (app2, id2, folder2, list) = (app.clone(), id.to_string(), folder.to_string(), res.clone());
        background(id, async move {
            let (a, f, l) = (id2.clone(), folder2.clone(), list.clone());
            cache::run((), move |c| c.save_list(&a, &f, page, &l)).await;
            if page == 0 && settings(&app2)["offlineDownload"] != json!(false) {
                let wanted: Vec<Value> = list["messages"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|m| m["size"].as_u64().unwrap_or(0) <= PREFETCH_MAX)
                    .map(|m| m["uid"].clone())
                    .collect();
                let _ = download(&app2, &id2, &folder2, wanted, None).await;
            }
        });
    }
    Ok(res)
}

/// Store missing sources of some messages in the cache.
async fn download(app: &AppHandle, id: &str, folder: &str, uids: Vec<Value>, progress: Option<&(dyn Fn(usize, usize) + Send + Sync)>) -> ApiResult<()> {
    if uids.is_empty() {
        return Ok(());
    }
    let account = open(app, id)?;
    let (a, f) = (id.to_string(), folder.to_string());
    let missing = cache::run(Vec::new(), move |c| c.missing_raw(&a, &f, &uids)).await;
    let total = missing.len();
    for (i, part) in missing.chunks(PREFETCH_CHUNK).enumerate() {
        let got = Backend::new(app, &account).raw_many(folder, part).await?;
        let (a, f) = (id.to_string(), folder.to_string());
        cache::run((), move |c| {
            for (uid, raw) in &got {
                c.save_raw(&a, &f, uid, raw)?;
            }
            Ok(())
        })
        .await;
        if let Some(p) = progress {
            p(((i + 1) * PREFETCH_CHUNK).min(total), total);
        }
    }
    Ok(())
}

/// Refresh the newest messages of every folder in the cache (at most every
/// 30 minutes), so a search finds them and they can be read offline.
async fn sync_folders(app: &AppHandle, id: &str, folders: &[Value]) {
    if settings(app)["offlineDownload"] == json!(false) {
        return;
    }
    {
        let mut s = STATE.lock();
        if s.last_sync.get(id).is_some_and(|t| t.elapsed() < SYNC_INTERVAL) {
            return;
        }
        s.last_sync.insert(id.to_string(), Instant::now());
    }
    let Ok(account) = open(app, id) else { return };
    for f in folders {
        if f["role"] == "all" {
            continue;
        }
        let path = f["path"].as_str().unwrap_or_default().to_string();
        let res = match Backend::new(app, &account).list_messages(&path, 0, "", Some(crate::store::DEFAULT_PAGE_SIZE)).await {
            Ok(r) => r,
            Err(e) if is_offline(&e) => return,
            Err(_) => continue,
        };
        let (a, p, l) = (id.to_string(), path.clone(), res.clone());
        cache::run((), move |c| c.save_list(&a, &p, 0, &l)).await;
        let wanted: Vec<Value> =
            res["messages"].as_array().into_iter().flatten().filter(|m| m["size"].as_u64().unwrap_or(0) <= PREFETCH_MAX).map(|m| m["uid"].clone()).collect();
        if let Err(e) = download(app, id, &path, wanted, None).await {
            if is_offline(&e) {
                return;
            }
        }
    }
}

/// Complete the folders the user keeps offline (every message).
async fn sync_offline(app: &AppHandle, id: &str, folders: Option<&[Value]>, force: bool) {
    let Ok(account) = open(app, id) else { return };
    if !cache_on(app, &account) {
        return;
    }
    let paths: Vec<String> = account["offlineFolders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|p| folders.is_none_or(|fs| fs.iter().any(|f| f["path"] == *p)))
        .map(str::to_string)
        .collect();
    if paths.is_empty() {
        return;
    }
    {
        let mut s = STATE.lock();
        if !force && s.last_offline.get(id).is_some_and(|t| t.elapsed() < OFFLINE_INTERVAL) {
            return;
        }
        s.last_offline.insert(id.to_string(), Instant::now());
    }
    for folder in paths {
        offline_folder(app, &account, &folder).await;
    }
}

async fn offline_folder(app: &AppHandle, account: &Value, folder: &str) {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    let report = |state: &str, done: usize, total: usize| {
        let p = json!({ "accountId": id, "folder": folder, "state": state, "done": done, "total": total });
        STATE.lock().offline_progress.insert((id.clone(), folder.to_string()), p.clone());
        crate::windows::to_mains(app, "offline:progress", p);
    };
    report("running", 0, 0);
    let result = async {
        let res = Backend::new(app, account).list_messages(folder, 0, "", None).await?;
        let (a, f, l) = (id.clone(), folder.to_string(), res.clone());
        cache::run((), move |c| c.save_list(&a, &f, 0, &l)).await;
        let wanted: Vec<Value> =
            res["messages"].as_array().into_iter().flatten().filter(|m| m["size"].as_u64().unwrap_or(0) <= OFFLINE_MAX).map(|m| m["uid"].clone()).collect();
        let (a, f) = (id.clone(), folder.to_string());
        let total = cache::run(Vec::new(), move |c| c.missing_raw(&a, &f, &wanted)).await;
        let n = total.len();
        report("running", 0, n);
        download(app, &id, folder, total, Some(&|done, all| report("running", done, all))).await?;
        Ok::<usize, ApiError>(n)
    }
    .await;
    match result {
        Ok(n) => report("done", n, n),
        Err(e) => report(if is_offline(&e) { "offline" } else { "error" }, 0, 0),
    }
}

/// Keep a folder offline (or not any more).
pub async fn set_offline_folder(app: &AppHandle, id: &str, folder: &str, on: bool) -> ApiResult<Value> {
    let list = store(app)?.set_offline_folder(id, folder, on)?;
    let account = open(app, id)?;
    if on {
        if !cache_on(app, &account) {
            return Err(ApiError::new("The offline cache is switched off.", "CACHE_OFF"));
        }
        let (app2, f) = (app.clone(), folder.to_string());
        background(id, async move { offline_folder(&app2, &account, &f).await });
    } else {
        STATE.lock().offline_progress.remove(&(id.to_string(), folder.to_string()));
    }
    Ok(list)
}

/// { folder: { count, cached, bytes, state, done, total, cacheOff } }.
pub async fn offline_status(app: &AppHandle, id: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    let on = cache_on(app, &account);
    let mut out = serde_json::Map::new();
    for folder in account["offlineFolders"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let empty = json!({ "count": 0, "cached": 0, "bytes": 0 });
        let mut stats = if on {
            let (a, f) = (id.to_string(), folder.to_string());
            cache::run(empty.clone(), move |c| c.folder_stats(&a, &f)).await
        } else {
            empty
        };
        let p = STATE.lock().offline_progress.get(&(id.to_string(), folder.to_string())).cloned().unwrap_or(Value::Null);
        stats["state"] = json!(p["state"].as_str().unwrap_or("idle"));
        stats["done"] = json!(p["done"].as_u64().unwrap_or(0));
        stats["total"] = json!(p["total"].as_u64().unwrap_or(0));
        stats["cacheOff"] = json!(!on);
        out.insert(folder.to_string(), stats);
    }
    Ok(Value::Object(out))
}

/* ------------------------------------------------------------------ */
/* Cache requests of the windows                                       */
/* ------------------------------------------------------------------ */

pub async fn cached_folders(app: &AppHandle, id: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    if !cache_on(app, &account) {
        return Ok(Value::Null);
    }
    let id = id.to_string();
    Ok(cache::run(None, move |c| c.get_folders(&id)).await.unwrap_or(Value::Null))
}

pub async fn cached_list(app: &AppHandle, id: &str, folder: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    if !cache_on(app, &account) {
        return Ok(Value::Null);
    }
    let size = crate::store::page_size(&account);
    let (a, f) = (id.to_string(), folder.to_string());
    Ok(cache::run(Value::Null, move |c| c.get_list(&a, &f, 0, size)).await)
}

async fn search_cache(ids: Vec<String>, query: &str, folder: Option<String>) -> Vec<Value> {
    let q = query.to_string();
    cache::run(Vec::new(), move |c| c.search(&ids, &q, folder.as_deref(), 200)).await
}

/// Search over several accounts (cache, and the local store of POP3).
pub async fn search_all(app: &AppHandle, ids: &[String], query: &str) -> ApiResult<Value> {
    let accounts: Vec<Value> = ids.iter().filter_map(|id| open(app, id).ok()).collect();
    let cached: Vec<String> = accounts.iter().filter(|a| cache_on(app, a)).filter_map(|a| a["id"].as_str().map(str::to_string)).collect();
    let mut results = search_cache(cached, query, None).await;
    for account in accounts.iter().filter(|a| Kind::of(a) == Kind::Pop3) {
        let b = Backend::new(app, account);
        for f in b.list_folders().await.unwrap_or_default() {
            let path = f["path"].as_str().unwrap_or_default();
            if let Ok(res) = b.list_messages(path, 0, query, None).await {
                for mut m in res["messages"].as_array().cloned().unwrap_or_default() {
                    m["accountId"] = account["id"].clone();
                    m["folder"] = json!(path);
                    results.push(m);
                }
            }
        }
    }
    results.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    let total = results.len();
    results.truncate(200);
    Ok(json!({ "total": total, "messages": results }))
}

pub async fn cache_stats() -> Value {
    cache::run(json!({ "messages": 0, "offline": 0, "bytes": 0 }), |c| c.stats()).await
}

pub async fn clear_cache() {
    cache::run((), |c| {
        c.clear();
        Ok(())
    })
    .await;
}

/* ------------------------------------------------------------------ */
/* Reading                                                             */
/* ------------------------------------------------------------------ */

/// Open an .eml file in a message window.
pub fn open_file(app: &AppHandle, file: PathBuf) {
    // A file of the system search index leads back to the message itself.
    let head = std::fs::File::open(&file).ok().and_then(|f| {
        use std::io::Read;
        let mut buf = Vec::new();
        f.take(64 * 1024).read_to_end(&mut buf).ok().map(|_| buf)
    });
    if let Some((account, folder, uid)) = head.as_deref().and_then(crate::sysindex::ref_of)
        && open(app, &account).is_ok()
        && crate::windows::open_message(app, &account, &folder, &uid, None).is_ok()
    {
        return;
    }
    let token = uuid::Uuid::new_v4().to_string();
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    STATE.lock().files.insert(token.clone(), file);
    let _ = crate::windows::open_message(app, FILE_ACCOUNT, "", &json!(token), Some(&name));
}

fn file_raw(token: &Value) -> ApiResult<Vec<u8>> {
    let file = STATE.lock().files.get(&uid_key(token)).cloned().ok_or_else(|| ApiError::new("The file is no longer available.", "NOT_FOUND"))?;
    if std::fs::metadata(&file)?.len() > MAX_FILE {
        return Err(ApiError::msg("The file is too large."));
    }
    Ok(std::fs::read(file)?)
}

/// The source of a message (cache first).
pub async fn raw_message(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<Vec<u8>> {
    if id == FILE_ACCOUNT {
        return file_raw(uid);
    }
    let account = open(app, id)?;
    let use_cache = cache_on(app, &account);
    if use_cache {
        let (a, f, u) = (id.to_string(), folder.to_string(), uid.clone());
        if let Some(raw) = cache::run(None, move |c| c.get_raw(&a, &f, &u)).await {
            return Ok(raw);
        }
    }
    let raw = match Backend::new(app, &account).raw_message(folder, uid).await {
        Ok(r) => r,
        Err(e) if use_cache && is_offline(&e) => {
            set_offline(app, id, true);
            return Err(offline_error());
        }
        Err(e) => return Err(explain(e, &account)),
    };
    if use_cache {
        let (a, f, u, r) = (id.to_string(), folder.to_string(), uid.clone(), raw.clone());
        tauri::async_runtime::spawn(cache::run((), move |c| c.save_raw(&a, &f, &u, &r)));
    }
    Ok(raw)
}

/// Parsed message after decryption: (parsed, security state).
pub async fn parse_message(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<(mime::Parsed, Value)> {
    let raw = raw_message(app, id, folder, uid).await?;
    let (inner, mut security) = if super::crypto::looks_protected(&raw) {
        let outer = mime::parse_headers(mime::header_block(&raw));
        super::crypto::unwrap(app, &raw, &outer.from_address(), &outer.date_or_now()).await
    } else {
        (raw, Value::Null)
    };
    let mut parsed = tauri::async_runtime::spawn_blocking(move || mime::parse(&inner)).await.map_err(|e| ApiError::msg(e.to_string()))?;
    if security["encrypted"].is_null() && parsed.text.contains("-----BEGIN PGP ") {
        if let Some((text, sec)) = super::crypto::unwrap_inline(app, &parsed.text, &parsed.from_address()).await {
            parsed.text = text;
            parsed.html.clear();
            security = sec;
        }
    }
    Ok((parsed, security))
}

/// Domains the user knows (address book, own addresses).
fn known_domains(app: &AppHandle) -> HashSet<String> {
    let mut out = crate::contacts::email_domains(app);
    if let Ok(s) = store(app) {
        for a in s.list_accounts().as_array().into_iter().flatten() {
            let mut add = |e: &Value| {
                if let Some((_, d)) = e.as_str().and_then(|e| e.rsplit_once('@')) {
                    out.insert(d.to_lowercase());
                }
            };
            add(&a["email"]);
            for i in a["identities"].as_array().into_iter().flatten() {
                add(&i["email"]);
            }
        }
    }
    out
}

/// Phishing hint for a first contact.
fn phishing_hint(app: &AppHandle, from: Option<&Addr>) -> Value {
    let Some(from) = from else { return Value::Null };
    if settings(app)["phishingHint"] == json!(false) || from.address.is_empty() {
        return Value::Null;
    }
    let address = from.address.trim().to_lowercase();
    let Some((_, domain)) = address.rsplit_once('@') else { return Value::Null };
    if crate::contacts::is_contact(app, &address) {
        return Value::Null;
    }
    checks::lookalike(domain, &known_domains(app))
}

/// The receipt request of a message, when it should be asked about.
async fn receipt_request(app: &AppHandle, id: &str, folder: &str, parsed: &mime::Parsed) -> String {
    if id == FILE_ACCOUNT {
        return String::new();
    }
    let to = checks::receipt_address(parsed.header("disposition-notification-to").unwrap_or_default());
    let Ok(s) = store(app) else { return String::new() };
    if to.is_empty() || s.mdn_handled(id, &parsed.message_id) {
        return String::new();
    }
    let role = STATE
        .lock()
        .known_folders
        .get(id)
        .and_then(|(_, f)| f.iter().find(|f| f["path"] == folder).and_then(|f| f["role"].as_str().map(str::to_string)))
        .unwrap_or_default();
    if ["junk", "sent", "drafts"].contains(&role.as_str()) {
        return String::new();
    }
    let Ok(account) = s.account(id) else { return String::new() };
    if compose::identities_of(&account).iter().any(|(_, _, e)| e.eq_ignore_ascii_case(&to)) {
        return String::new();
    }
    to
}

fn draft_security_of(v: Option<&str>) -> Value {
    match v {
        Some(v) => json!({ "sign": v.contains("sign=1"), "encrypt": v.contains("encrypt=1") }),
        None => Value::Null,
    }
}

fn attachment_list_of(parsed: &mime::Parsed) -> Vec<Value> {
    parsed
        .attachments
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.related)
        .map(|(i, a)| {
            json!({
                "index": i,
                "filename": if a.filename.is_empty() { format!("attachment-{}", i + 1) } else { a.filename.clone() },
                "contentType": a.content_type, "size": a.content.len(), "related": false,
                "risk": checks::assess(&a.filename, &a.content, &a.content_type),
            })
        })
        .collect()
}

/// A message for the reader.
pub async fn get_message(app: &AppHandle, id: &str, folder: &str, uid: &Value, opts: &Value) -> ApiResult<Value> {
    let (parsed, security) = parse_message(app, id, folder, uid).await?;
    let date = parsed.date_or_now();
    if id != FILE_ACCOUNT {
        if let Some(h) = parsed.header("autocrypt") {
            super::crypto::learn_autocrypt(app, h, &parsed.from_address(), &date).await;
        }
        if opts["markSeen"] != json!(false) {
            let (app2, id2, f, u) = (app.clone(), id.to_string(), folder.to_string(), uid.clone());
            tauri::async_runtime::spawn(async move {
                let _ = set_flags(&app2, &id2, &f, &u, &json!({ "seen": true })).await;
            });
        }
    }
    let unsub = checks::unsubscribe_of(&parsed.headers);
    Ok(json!({
        "uid": uid,
        "subject": parsed.subject,
        "from": mime::addrs_json(&parsed.from),
        "to": mime::addrs_json(&parsed.to),
        "cc": mime::addrs_json(&parsed.cc),
        "bcc": mime::addrs_json(&parsed.bcc),
        "replyTo": mime::addrs_json(&parsed.reply_to),
        "date": date,
        "messageId": parsed.message_id,
        "inReplyTo": parsed.in_reply_to,
        "references": parsed.references,
        "html": parsed.html,
        "text": parsed.text,
        "auth": checks::sender_check(&parsed.headers),
        "lookalike": phishing_hint(app, parsed.from.first()),
        "security": security,
        "keys": super::crypto::keys_in_attachments(&parsed.attachments),
        "draftSecurity": draft_security_of(parsed.header("x-mails-security")),
        "priority": parsed.priority(),
        "mdnTo": receipt_request(app, id, folder, &parsed).await,
        "unsubscribe": checks::unsubscribe_kind(&unsub),
        "listKey": checks::list_key(&parsed.headers, &parsed.from_address()),
        "attachments": attachment_list_of(&parsed),
    }))
}

/* ------------------------------------------------------------------ */
/* Attachments                                                         */
/* ------------------------------------------------------------------ */

/// One attachment: (file name, content type, content).
pub async fn get_attachment(app: &AppHandle, id: &str, folder: &str, uid: &Value, index: usize) -> ApiResult<(String, String, Vec<u8>)> {
    let (parsed, _) = parse_message(app, id, folder, uid).await?;
    let a = parsed.attachments.into_iter().nth(index).ok_or_else(|| ApiError::new("Attachment not found", "ATTACHMENT_GONE"))?;
    let name = if a.filename.is_empty() { format!("attachment-{}", index + 1) } else { a.filename };
    Ok((name, a.content_type, a.content))
}

/// What the preview shows of an attachment.
pub fn preview_of(name: &str, content_type: &str, content: &[u8]) -> Value {
    use base64::Engine;
    const TEXT_MAX: usize = 1024 * 1024;
    const MEDIA_MAX: usize = 200 * 1024 * 1024;
    let t = content_type.to_lowercase();
    let t = t.split(';').next().unwrap_or_default().trim().to_string();
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    let b64 = |c: &[u8]| base64::engine::general_purpose::STANDARD.encode(c);
    if ["image/png", "image/jpeg", "image/jpg", "image/gif", "image/webp", "image/bmp", "image/avif"].contains(&t.as_str()) {
        return json!({ "filename": name, "kind": "image", "url": format!("data:{t};base64,{}", b64(content)) });
    }
    if t == "application/pdf" || ext == "pdf" {
        return json!({ "filename": name, "kind": "pdf" });
    }
    let text_type = t.starts_with("text/")
        && ["plain", "csv", "markdown", "x-markdown", "xml", "x-log", "tab-separated-values", "calendar", "vcard", "x-vcard"].contains(&&t[5..])
        || ["application/json", "application/xml", "application/x-yaml", "application/yaml"].contains(&t.as_str());
    let generic = t.is_empty() || t == "application/octet-stream";
    let text_name = ["txt", "log", "csv", "tsv", "md", "json", "xml", "yml", "yaml", "ini", "conf", "cfg", "vcf", "ics"].contains(&ext.as_str());
    if text_type || (generic && text_name) {
        let text = String::from_utf8(content.to_vec()).unwrap_or_else(|_| content.iter().map(|&b| b as char).collect());
        let truncated = text.chars().count() > TEXT_MAX;
        return json!({ "filename": name, "kind": "text", "text": text.chars().take(TEXT_MAX).collect::<String>(), "truncated": truncated });
    }
    let media = |kind: &str, ct: &str| {
        if content.len() > MEDIA_MAX {
            json!({ "filename": name, "kind": "none" })
        } else {
            json!({ "filename": name, "kind": kind, "contentType": ct, "dataBase64": b64(content) })
        }
    };
    let audio = ["audio/mpeg", "audio/mp3", "audio/mp4", "audio/x-m4a", "audio/aac", "audio/ogg", "audio/opus", "audio/wav", "audio/x-wav", "audio/wave", "audio/webm", "audio/flac", "audio/x-flac"];
    if audio.contains(&t.as_str()) {
        return media("audio", &t);
    }
    if ["video/mp4", "video/webm", "video/ogg", "video/quicktime"].contains(&t.as_str()) {
        return media("video", if t == "video/quicktime" { "video/mp4" } else { &t });
    }
    if generic {
        let by_ext = match ext.as_str() {
            "mp3" => Some(("audio", "audio/mpeg")),
            "m4a" => Some(("audio", "audio/mp4")),
            "aac" => Some(("audio", "audio/aac")),
            "ogg" | "opus" => Some(("audio", "audio/ogg")),
            "wav" => Some(("audio", "audio/wav")),
            "flac" => Some(("audio", "audio/flac")),
            "mp4" | "m4v" | "mov" => Some(("video", "video/mp4")),
            "webm" => Some(("video", "video/webm")),
            "ogv" => Some(("video", "video/ogg")),
            _ => None,
        };
        if let Some((k, ct)) = by_ext {
            return media(k, ct);
        }
    }
    json!({ "filename": name, "kind": "none" })
}

/// Attachments of several messages (overview of a folder), newest first.
pub async fn attachment_list(app: &AppHandle, items: &[Value]) -> Value {
    let list: Vec<Value> = items.iter().take(ATTACHMENT_LIST_MAX).cloned().collect();
    let total = list.len();
    let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = futures_util::stream::iter(list.into_iter().map(|it| {
        let (app, done) = (app.clone(), Arc::clone(&done));
        async move {
            let id = it["accountId"].as_str().unwrap_or_default().to_string();
            let folder = it["folder"].as_str().unwrap_or_default().to_string();
            let mut out = Vec::new();
            if let Ok((parsed, _)) = parse_message(&app, &id, &folder, &it["uid"]).await {
                for (index, a) in parsed.attachments.iter().enumerate().filter(|(_, a)| !a.related) {
                    out.push(json!({
                        "accountId": id, "folder": folder, "uid": it["uid"], "index": index,
                        "filename": if a.filename.is_empty() { format!("attachment-{}", index + 1) } else { a.filename.clone() },
                        "contentType": a.content_type, "size": a.content.len(),
                        "risk": checks::assess(&a.filename, &a.content, &a.content_type),
                        "subject": parsed.subject, "from": parsed.from.first().map(Addr::to_json).unwrap_or_else(|| json!({})),
                        "date": parsed.date_or_now(),
                    }));
                }
            }
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if total > 10 && (n % 10 == 0 || n == total) {
                crate::windows::to_mains(&app, "progress", json!({ "done": n, "total": total }));
            }
            out
        }
    }));
    use futures_util::StreamExt;
    let mut all: Vec<Value> = results.buffer_unordered(4).collect::<Vec<_>>().await.into_iter().flatten().collect();
    all.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    json!(all)
}

/// Save attachments into a folder: all of some messages, or single ones
/// (with `index`). Existing names get a number; nothing is overwritten.
pub async fn save_attachments_to(app: &AppHandle, items: &[Value], dir: &Path) -> ApiResult<Vec<PathBuf>> {
    let mut taken: HashSet<String> =
        std::fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_lowercase()).collect();
    // Messages are read once, even for several of their attachments.
    let mut by_message: Vec<(Value, Vec<usize>)> = Vec::new();
    for it in items {
        let key = |v: &Value| (v["accountId"].clone(), v["folder"].clone(), v["uid"].clone());
        let pos = by_message.iter().position(|(m, _)| key(m) == key(it));
        let i = pos.unwrap_or_else(|| {
            by_message.push((it.clone(), Vec::new()));
            by_message.len() - 1
        });
        if let Some(n) = it["index"].as_u64() {
            by_message[i].1.push(n as usize);
        }
    }
    let mut written = Vec::new();
    for (m, indexes) in by_message {
        let (parsed, _) = parse_message(app, m["accountId"].as_str().unwrap_or_default(), m["folder"].as_str().unwrap_or_default(), &m["uid"]).await?;
        for (index, a) in parsed.attachments.iter().enumerate() {
            if if indexes.is_empty() { a.related } else { !indexes.contains(&index) } {
                continue;
            }
            let name = crate::files::free_name(&crate::files::safe_file_name_or(&a.filename, &format!("attachment-{}", index + 1)), &mut taken);
            let file = dir.join(&name);
            std::fs::OpenOptions::new().write(true).create_new(true).open(&file).and_then(|mut f| std::io::Write::write_all(&mut f, &a.content))?;
            checks::mark_downloaded(&file);
            written.push(file);
        }
    }
    Ok(written)
}

/// Write the attachments of a draft into a fresh private folder (the
/// composer attaches them again).
pub async fn draft_attachments(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<Value> {
    let (parsed, _) = parse_message(app, id, folder, uid).await?;
    let dir = app.state::<App>().fresh_temp_dir()?;
    let mut out = Vec::new();
    for (i, a) in parsed.attachments.iter().filter(|a| !a.related).enumerate() {
        let name = crate::files::safe_file_name_or(&a.filename, &format!("attachment-{}", i + 1));
        let file = dir.join(format!("{i}-{name}"));
        std::fs::write(&file, &a.content)?;
        out.push(json!({ "path": file.to_string_lossy(), "name": name, "size": a.content.len() }));
    }
    Ok(json!(out))
}

/* ------------------------------------------------------------------ */
/* Changing messages                                                   */
/* ------------------------------------------------------------------ */

pub async fn set_flags(app: &AppHandle, id: &str, folder: &str, uid: &Value, flags: &Value) -> ApiResult<()> {
    let account = open(app, id)?;
    Backend::new(app, &account).set_flags(folder, uid, flags).await.map_err(|e| explain(e, &account))?;
    let (a, f, u, fl) = (id.to_string(), folder.to_string(), uid.clone(), flags.clone());
    cache::run((), move |c| c.set_flags(&a, &f, &u, &fl)).await;
    Ok(())
}

/// An IMAP keyword: printable ASCII without atom-specials or backslash.
pub fn clean_keyword(k: &str) -> String {
    k.chars()
        .map(|c| if ('\x21'..='\x7e').contains(&c) && !"(){}%*\"\\]".contains(c) { c } else { '_' })
        .take(64)
        .collect()
}

pub async fn set_tags(app: &AppHandle, id: &str, folder: &str, uid: &Value, add: &Value, remove: &Value) -> ApiResult<Vec<String>> {
    let account = open(app, id)?;
    let clean = |list: &Value| -> Vec<Value> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter(|x| x.is_object())
            .map(|x| json!({ "name": crate::json::s(&x["name"], 100), "keyword": clean_keyword(x["keyword"].as_str().unwrap_or_default()) }))
            .filter(|x| x["name"] != "" || x["keyword"] != "")
            .collect()
    };
    let tags = Backend::new(app, &account).set_tags(folder, uid, &clean(add), &clean(remove)).await.map_err(|e| explain(e, &account))?;
    let (a, f, u, t) = (id.to_string(), folder.to_string(), uid.clone(), tags.clone());
    cache::run((), move |c| c.set_tags(&a, &f, &u, &t)).await;
    Ok(tags)
}

/// Move; the uid in the target folder when known (else null).
pub async fn move_message(app: &AppHandle, id: &str, folder: &str, uid: &Value, target: &str) -> ApiResult<Value> {
    if folder == target {
        return Ok(uid.clone());
    }
    let account = open(app, id)?;
    let new_uid = Backend::new(app, &account).move_message(folder, uid, target).await.map_err(|e| explain(e, &account))?;
    let (a, f, u, t, n) = (id.to_string(), folder.to_string(), uid.clone(), target.to_string(), new_uid.clone());
    cache::run((), move |c| c.move_message(&a, &f, &u, &t, &n)).await;
    Ok(new_uid)
}

/// Delete permanently (also from the cache).
async fn expunge(app: &AppHandle, account: &Value, folder: &str, uid: &Value) -> ApiResult<()> {
    Backend::new(app, account).expunge(folder, uid).await.map_err(|e| explain(e, account))?;
    let (a, f, u) = (account["id"].as_str().unwrap_or_default().to_string(), folder.to_string(), uid.clone());
    cache::run((), move |c| c.remove_message(&a, &f, &u)).await;
    Ok(())
}

/// The trash: the folder with the role, or the fixed one of the APIs (so
/// a message is never deleted permanently by mistake).
async fn trash_folder(app: &AppHandle, id: &str, account: &Value) -> Option<String> {
    folder_by_role(app, id, "trash").await.ok().flatten().or_else(|| Kind::of(account).trash().map(str::to_string))
}

/// Delete: to the trash, or permanently when already in the trash.
pub async fn delete_message(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<Value> {
    let account = open(app, id)?;
    if let Some(trash) = trash_folder(app, id, &account).await.filter(|t| t != folder) {
        let new_uid = move_message(app, id, folder, uid, &trash).await?;
        return Ok(json!({ "folder": trash, "uid": new_uid }));
    }
    expunge(app, &account, folder, uid).await?;
    Ok(json!({ "permanent": true }))
}

/// Undo a move: back to `target` (found by Message-ID if the uid is unknown).
pub async fn restore_message(app: &AppHandle, id: &str, folder: &str, uid: &Value, target: &str, message_id: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    let mut current = uid.clone();
    if current.is_null() && !message_id.is_empty() {
        current = Backend::new(app, &account).find_by_message_id(folder, message_id).await.map_err(|e| explain(e, &account))?;
    }
    if current.is_null() {
        return Err(ApiError::new("The message was not found any more.", "UNDO_GONE"));
    }
    if folder == target {
        return Ok(json!({ "folder": folder, "uid": current }));
    }
    if !message_id.is_empty() {
        store(app)?.take_spam_origin(id, message_id);
    }
    let new_uid = move_message(app, id, folder, &current, target).await?;
    Ok(json!({ "folder": target, "uid": new_uid }))
}

async fn junk_folder(app: &AppHandle, id: &str, account: &Value) -> ApiResult<String> {
    if let Some(j) = folder_by_role(app, id, "junk").await? {
        return Ok(j);
    }
    match Kind::of(account) {
        Kind::Gmail => Ok("SPAM".into()),
        Kind::Graph => Ok("junkemail".into()),
        _ => Err(ApiError::new("This account has no junk folder.", "NO_JUNK")),
    }
}

/// Spam: tell the server (junk keywords) and move to the junk folder.
pub async fn mark_spam(app: &AppHandle, id: &str, folder: &str, uid: &Value, info: &Value) -> ApiResult<Value> {
    let account = open(app, id)?;
    let target = junk_folder(app, id, &account).await?;
    if folder == target {
        return Ok(json!({ "folder": folder, "uid": uid }));
    }
    let _ = Backend::new(app, &account).set_flags(folder, uid, &json!({ "junk": true })).await;
    let new_uid = move_message(app, id, folder, uid, &target).await?;
    if let Some(mid) = info["messageId"].as_str().filter(|m| !m.is_empty()) {
        store(app)?.remember_spam_origin(id, mid, folder)?;
    }
    Ok(json!({ "folder": target, "uid": new_uid }))
}

/// Not spam: back to where it came from (or the inbox).
pub async fn unmark_spam(app: &AppHandle, id: &str, folder: &str, uid: &Value, info: &Value) -> ApiResult<Value> {
    let account = open(app, id)?;
    let folders = list_folders(app, id).await?;
    let origin = info["messageId"].as_str().and_then(|m| store(app).ok()?.take_spam_origin(id, m));
    let inbox = folders.iter().find(|f| f["role"] == "inbox").and_then(|f| f["path"].as_str()).unwrap_or("INBOX").to_string();
    let target = origin.filter(|o| o != folder && folders.iter().any(|f| f["path"] == *o)).unwrap_or(inbox);
    let _ = Backend::new(app, &account).set_flags(folder, uid, &json!({ "junk": false })).await;
    let new_uid = move_message(app, id, folder, uid, &target).await?;
    Ok(json!({ "folder": target, "uid": new_uid }))
}

/* ------------------------------------------------------------------ */
/* Sending and drafts                                                  */
/* ------------------------------------------------------------------ */

/// Sign / encrypt when asked.
async fn secure(app: &AppHandle, id: &str, raw: Vec<u8>, security: &Value, recipients: &[String], draft: bool) -> ApiResult<Vec<u8>> {
    if !crate::json::truthy(&security["sign"]) && !crate::json::truthy(&security["encrypt"]) {
        return Ok(raw);
    }
    super::crypto::protect(app, id, &raw, security, recipients, draft).await
}

/// Send a message of the composer.
pub async fn send_mail(app: &AppHandle, id: &str, mail: &Value) -> ApiResult<()> {
    let account = open(app, id)?;
    let mut msg = compose::build(&app.state::<App>(), &account, mail)?;
    let autocrypt = super::crypto::autocrypt_for(app, id, &msg.from.address).await;
    if !autocrypt.is_empty() {
        msg.headers.push(("Autocrypt".into(), autocrypt));
    }
    let recipients: Vec<String> = msg.recipients().into_iter().map(|a| a.address).collect();
    let raw = secure(app, id, compose::compile(&msg)?, &mail["security"], &recipients, false).await?;
    let wire = compose::without_bcc(&raw);
    let sent = folder_by_role(app, id, "sent").await.ok().flatten();
    if let Err(e) = Backend::new(app, &account).send(&msg.from, &recipients, &wire, &raw, sent.as_deref()).await {
        if account["authType"] == "oauth2" {
            crate::oauth::invalidate(id);
        }
        return Err(explain(e, &account));
    }
    let draft = &mail["draft"];
    if !draft["uid"].is_null() {
        let _ = expunge(app, &account, draft["folder"].as_str().unwrap_or_default(), &draft["uid"]).await;
    }
    let reply = &mail["replyTo"];
    if reply.is_object() && !reply["uid"].is_null() {
        let _ = set_flags(app, id, reply["folder"].as_str().unwrap_or_default(), &reply["uid"], &json!({ "answered": true })).await;
    }
    if crate::json::truthy(&settings(app)["collectRecipients"]) && !crate::json::truthy(&mail["noContacts"]) {
        crate::contacts::collect(app, &msg.recipients());
    }
    Ok(())
}

/// Save a draft (replacing the previous one): { folder, uid }.
pub async fn save_draft(app: &AppHandle, id: &str, mail: &Value, previous: &Value) -> ApiResult<Value> {
    let account = open(app, id)?;
    let drafts = folder_by_role(app, id, "drafts").await?.ok_or_else(|| ApiError::new("This account has no drafts folder.", "NO_DRAFTS"))?;
    let mut msg = compose::build(&app.state::<App>(), &account, mail)?;
    msg.message_id = format!("{}@mails.draft", uuid::Uuid::new_v4());
    let sec = &mail["security"];
    let (sign, encrypt) = (crate::json::truthy(&sec["sign"]), crate::json::truthy(&sec["encrypt"]));
    if sign || encrypt {
        msg.headers.push(("X-Mails-Security".into(), format!("sign={}; encrypt={}", u8::from(sign), u8::from(encrypt))));
    }
    let mut raw = compose::compile(&msg)?;
    if encrypt {
        raw = secure(app, id, raw, &json!({ "encrypt": true }), &[], true).await?;
    }
    let b = Backend::new(app, &account);
    let mut uid = b.append(&drafts, &raw, &json!({ "seen": true, "draft": true })).await.map_err(|e| explain(e, &account))?;
    if uid.is_null() {
        uid = b.find_by_message_id(&drafts, &msg.message_id).await.unwrap_or(Value::Null);
    }
    if previous.is_object() && !previous["uid"].is_null() {
        let _ = expunge(app, &account, previous["folder"].as_str().unwrap_or_default(), &previous["uid"]).await;
    }
    Ok(json!({ "folder": drafts, "uid": uid }))
}

pub async fn delete_draft(app: &AppHandle, id: &str, draft: &Value) -> ApiResult<()> {
    if !draft.is_object() || draft["uid"].is_null() {
        return Ok(());
    }
    let account = open(app, id)?;
    expunge(app, &account, draft["folder"].as_str().unwrap_or_default(), &draft["uid"]).await
}

/// Answer a read receipt request: send (true) or refuse (false).
pub async fn answer_receipt(app: &AppHandle, id: &str, folder: &str, uid: &Value, send: bool, texts: &Value) -> ApiResult<bool> {
    let raw = raw_message(app, id, folder, uid).await?;
    let parsed = mime::parse(&raw);
    let to = checks::receipt_address(parsed.header("disposition-notification-to").unwrap_or_default());
    let account = open(app, id)?;
    if send && !to.is_empty() {
        let addressed: Vec<String> = parsed.to.iter().chain(&parsed.cc).map(|a| a.address.to_lowercase()).collect();
        let ids = compose::identities_of(&account);
        let (_, name, email) = ids.iter().find(|(_, _, e)| addressed.contains(&e.to_lowercase())).or(ids.first()).cloned().unwrap_or_default();
        let from = Addr { name, address: email };
        let header_text = String::from_utf8_lossy(mime::header_block(&raw)).into_owned();
        let receipt = checks::build_receipt(
            &from,
            &to,
            &parsed.subject,
            &if parsed.message_id.is_empty() { String::new() } else { format!("<{}>", parsed.message_id.trim_matches(['<', '>'])) },
            &header_text,
            texts["text"].as_str().unwrap_or("The message was displayed."),
            texts["subjectPrefix"].as_str().unwrap_or("Read:"),
        );
        if let Err(e) = Backend::new(app, &account).send(&from, std::slice::from_ref(&to), &receipt, &receipt, None).await {
            if account["authType"] == "oauth2" {
                crate::oauth::invalidate(id);
            }
            return Err(explain(e, &account));
        }
    }
    store(app)?.set_mdn_handled(id, &parsed.message_id)?;
    let _ = Backend::new(app, &account).set_flags(folder, uid, &json!({ "mdnSent": true })).await;
    Ok(true)
}

/// Leave the newsletter a message came from.
pub async fn unsubscribe_from(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<Value> {
    let (parsed, _) = parse_message(app, id, folder, uid).await?;
    let info = checks::unsubscribe_of(&parsed.headers);
    if info.is_null() {
        return Err(ApiError::new("This message names no way to unsubscribe.", "NO_UNSUBSCRIBE"));
    }
    let host = |u: &str| url::Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    if let Some(u) = info["oneClick"].as_str() {
        checks::one_click(u).await?;
        return Ok(json!({ "done": true, "method": "oneClick", "host": host(u) }));
    }
    if let Some(m) = info["mailto"].as_str() {
        let (to, subject, text) = checks::parse_mailto(m);
        let account = open(app, id)?;
        let addressed: Vec<String> = parsed.to.iter().chain(&parsed.cc).map(|a| a.address.to_lowercase()).collect();
        let identity = compose::identities_of(&account)
            .into_iter()
            .find(|(i, _, e)| !i.is_empty() && addressed.contains(&e.to_lowercase()))
            .map(|(i, _, _)| i)
            .unwrap_or_default();
        send_mail(app, id, &json!({ "to": to, "subject": subject, "text": format!("{text}\n"), "identity": identity, "noContacts": true })).await?;
        let shown = to.split_once('@').map_or(to.clone(), |(_, d)| d.to_string());
        return Ok(json!({ "done": true, "method": "mailto", "host": shown }));
    }
    let web = info["web"].as_str().unwrap_or_default();
    Ok(json!({ "done": false, "method": "web", "url": web, "host": host(web) }))
}

/* ------------------------------------------------------------------ */
/* Rules                                                               */
/* ------------------------------------------------------------------ */

/// Run the rules on the new messages of an inbox listing; messages that
/// leave the inbox are taken out of the listing. Returns how many changed.
pub async fn run_rules(app: &AppHandle, account: &Value, folder: &str, res: &mut Value, all: bool) -> usize {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    let inbox = folder_by_role(app, &id, "inbox").await.ok().flatten().unwrap_or_else(|| "INBOX".into());
    if inbox != folder {
        return 0;
    }
    let Ok(s) = store(app) else { return 0 };
    let st = s.settings();
    let seen = s.rule_seen(&id);
    let active = !super::rules::rules_for(&st["rules"], &id).is_empty() || st["blockedSenders"].as_array().is_some_and(|b| !b.is_empty());
    let mut checked = Vec::new();
    let mut removed = HashSet::new();
    let mut changed = 0;
    for msg in res["messages"].as_array().cloned().unwrap_or_default() {
        let key = super::rules::seen_key(folder, &msg);
        if !all && seen.as_ref().is_some_and(|s| s.contains(&key)) {
            continue;
        }
        checked.push(key);
        // The first check of an account only remembers what is there.
        if (!all && seen.is_none()) || !active {
            continue;
        }
        let actions = super::rules::plan(&msg, &st["rules"], &st["blockedSenders"], &id);
        if actions.is_empty() {
            continue;
        }
        changed += 1;
        let uid = &msg["uid"];
        let result = async {
            for a in &actions {
                match a["type"].as_str().unwrap_or_default() {
                    "read" => set_flags(app, &id, folder, uid, &json!({ "seen": true })).await?,
                    "flag" => set_flags(app, &id, folder, uid, &json!({ "flagged": true })).await?,
                    "tag" => {
                        if let Some(tag) = st["tags"].as_array().into_iter().flatten().find(|t| t["id"] == a["tagId"]) {
                            let name = tag["name"].as_str().filter(|n| !n.is_empty()).or(tag["keyword"].as_str()).unwrap_or_default();
                            set_tags(app, &id, folder, uid, &json!([{ "name": name, "keyword": tag["keyword"] }]), &json!([])).await?;
                        }
                    }
                    _ => {}
                }
            }
            let away = actions.iter().find(|a| ["move", "delete", "junk"].contains(&a["type"].as_str().unwrap_or_default()));
            if let Some(a) = away {
                match a["type"].as_str().unwrap_or_default() {
                    "move" if a["folder"] != folder => {
                        move_message(app, &id, folder, uid, a["folder"].as_str().unwrap_or_default()).await?;
                        removed.insert(uid_key(uid));
                    }
                    "delete" => {
                        delete_message(app, &id, folder, uid).await?;
                        removed.insert(uid_key(uid));
                    }
                    "junk" => {
                        mark_spam(app, &id, folder, uid, &json!({ "messageId": msg["messageId"] })).await?;
                        removed.insert(uid_key(uid));
                    }
                    _ => {}
                }
            }
            Ok::<(), ApiError>(())
        }
        .await;
        // A rule that cannot be carried out leaves the message as it is.
        let _ = result;
    }
    if !checked.is_empty() || seen.is_none() {
        let _ = s.add_rule_seen(&id, &checked);
    }
    if !removed.is_empty() {
        let kept: Vec<Value> = res["messages"].as_array().into_iter().flatten().filter(|m| !removed.contains(&uid_key(&m["uid"]))).cloned().collect();
        res["total"] = json!(res["total"].as_u64().unwrap_or(0).saturating_sub(removed.len() as u64));
        res["messages"] = json!(kept);
    }
    changed
}

/// "Apply rules now" on the first page of the inbox.
pub async fn apply_rules(app: &AppHandle, id: &str) -> ApiResult<usize> {
    let account = open(app, id)?;
    let inbox = folder_by_role(app, id, "inbox").await?.unwrap_or_else(|| "INBOX".into());
    let mut res = Backend::new(app, &account).list_messages(&inbox, 0, "", crate::store::page_size(&account)).await.map_err(|e| explain(e, &account))?;
    Ok(run_rules(app, &account, &inbox, &mut res, true).await)
}

/* ------------------------------------------------------------------ */
/* Smart mailboxes and history                                         */
/* ------------------------------------------------------------------ */

const SMART_SKIP: [&str; 5] = ["trash", "junk", "drafts", "sent", "snoozed"];

async fn cached_folder_list(id: &str) -> Vec<Value> {
    if let Some((_, f)) = STATE.lock().known_folders.get(id) {
        return f.clone();
    }
    let id = id.to_string();
    cache::run(None, move |c| c.get_folders(&id)).await.and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn smart_match(kind: &str, m: &Value, since: &str, tag: &Value) -> bool {
    match kind {
        "tag" => {
            let want: Vec<String> = [&tag["keyword"], &tag["name"]].iter().filter_map(|x| x.as_str()).filter(|x| !x.is_empty()).map(str::to_lowercase).collect();
            m["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|t| want.contains(&t.to_lowercase()))
        }
        "unread" => !crate::json::truthy(&m["seen"]),
        "flagged" => crate::json::truthy(&m["flagged"]),
        "today" => m["date"].as_str().unwrap_or_default() >= since,
        _ => crate::json::truthy(&m["hasAttachments"]),
    }
}

/// Messages of a smart mailbox over several accounts, newest first.
pub async fn smart_list(app: &AppHandle, ids: &[String], kind: &str, since: &str, tag: &Value) -> Value {
    if !["unread", "flagged", "today", "attachments", "tag"].contains(&kind) {
        return json!([]);
    }
    let mut cached = Vec::new();
    let mut results = Vec::new();
    for id in ids {
        let Ok(account) = open(app, id) else { continue };
        let exclude: Vec<String> = cached_folder_list(id)
            .await
            .iter()
            .filter(|f| SMART_SKIP.contains(&f["role"].as_str().unwrap_or_default()))
            .filter_map(|f| f["path"].as_str().map(str::to_string))
            .collect();
        if Kind::of(&account) == Kind::Pop3 {
            let b = Backend::new(app, &account);
            for f in b.list_folders().await.unwrap_or_default() {
                let path = f["path"].as_str().unwrap_or_default();
                if SMART_SKIP.contains(&f["role"].as_str().unwrap_or_default()) || exclude.iter().any(|e| e == path) {
                    continue;
                }
                if let Ok(res) = b.list_messages(path, 0, "", None).await {
                    for mut m in res["messages"].as_array().cloned().unwrap_or_default() {
                        if smart_match(kind, &m, since, tag) {
                            m["accountId"] = json!(id);
                            m["folder"] = json!(path);
                            results.push(m);
                        }
                    }
                }
            }
        } else if cache_on(app, &account) {
            cached.push((id.clone(), exclude));
        }
    }
    if !cached.is_empty() {
        let (k, s, t) = (kind.to_string(), since.to_string(), tag.clone());
        results.extend(cache::run(Vec::new(), move |c| c.smart_list(&cached, &k, &s, &t, 500)).await);
    }
    results.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    results.truncate(500);
    json!(results)
}

/// All messages from and to a person, newest first (cache and POP3).
pub async fn contact_history(app: &AppHandle, ids: &[String], addresses: &[String]) -> Value {
    let wanted: HashSet<String> = addresses.iter().map(|a| a.trim().to_lowercase()).filter(|a| a.contains('@')).collect();
    if wanted.is_empty() {
        return json!({ "messages": [], "last": "", "received": 0, "sent": 0, "total": 0 });
    }
    let mut found = Vec::new();
    let mut cached = Vec::new();
    for id in ids {
        let Ok(account) = open(app, id) else { continue };
        let exclude: Vec<String> = cached_folder_list(id)
            .await
            .iter()
            .filter(|f| ["trash", "junk"].contains(&f["role"].as_str().unwrap_or_default()))
            .filter_map(|f| f["path"].as_str().map(str::to_string))
            .collect();
        if Kind::of(&account) == Kind::Pop3 {
            let b = Backend::new(app, &account);
            for f in b.list_folders().await.unwrap_or_default() {
                if ["trash", "junk"].contains(&f["role"].as_str().unwrap_or_default()) {
                    continue;
                }
                let path = f["path"].as_str().unwrap_or_default();
                for mut m in b.list_messages(path, 0, "", None).await.ok().and_then(|r| r["messages"].as_array().cloned()).unwrap_or_default() {
                    let people = std::iter::once(&m["from"]["address"]).chain(m["to"].as_array().into_iter().flatten().map(|x| &x["address"]));
                    if people.filter_map(Value::as_str).any(|p| wanted.contains(&p.to_lowercase())) {
                        m["accountId"] = json!(id);
                        m["folder"] = json!(path);
                        found.push(m);
                    }
                }
            }
        } else if cache_on(app, &account) {
            cached.push((id.clone(), exclude));
        }
    }
    if !cached.is_empty() {
        let w: Vec<String> = wanted.iter().cloned().collect();
        found.extend(cache::run(Vec::new(), move |c| c.contact_history(&cached, &w, 1000)).await);
    }
    found.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
    // A message kept in two folders (labels, "All Mail") counts once.
    let mut seen = HashSet::new();
    let mut messages = Vec::new();
    for mut m in found {
        let key = match m["messageId"].as_str().filter(|x| !x.is_empty()) {
            Some(mid) => format!("{}|{mid}", m["accountId"]),
            None => format!("{}|{}|{}", m["accountId"], m["folder"], m["uid"]),
        };
        if !seen.insert(key) {
            continue;
        }
        let incoming = wanted.contains(&m["from"]["address"].as_str().unwrap_or_default().to_lowercase());
        m["incoming"] = json!(incoming);
        messages.push(m);
    }
    let received = messages.iter().filter(|m| m["incoming"] == true).count();
    let total = messages.len();
    let last = messages.first().map(|m| m["date"].clone()).unwrap_or(json!(""));
    messages.truncate(300);
    json!({ "messages": messages, "last": last, "received": received, "sent": total - received, "total": total })
}

/* ------------------------------------------------------------------ */
/* Cleaning up and storage                                             */
/* ------------------------------------------------------------------ */

/// Empty trash and junk of old messages as configured for the account.
pub async fn cleanup(app: &AppHandle, id: &str) -> ApiResult<usize> {
    let account = open(app, id)?;
    let mut count = 0;
    for role in ["trash", "junk"] {
        let days = account["cleanup"][role].as_i64().unwrap_or(0);
        if days <= 0 {
            continue;
        }
        let Some(folder) = folder_by_role(app, id, role).await.ok().flatten() else { continue };
        count += Backend::new(app, &account).purge_older(&folder, days).await.map_err(|e| explain(e, &account))?;
        let (a, f) = (id.to_string(), folder.clone());
        cache::run((), move |c| c.remove_folder(&a, &f)).await;
    }
    Ok(count)
}

/// "Empty trash": only the trash folder itself can be emptied.
pub async fn empty_trash(app: &AppHandle, id: &str, folder: &str) -> ApiResult<usize> {
    let account = open(app, id)?;
    let trash = trash_folder(app, id, &account).await;
    if trash.as_deref() != Some(folder) {
        return Err(ApiError::new("Only the trash folder can be emptied.", "NOT_TRASH"));
    }
    let count = Backend::new(app, &account).purge_older(folder, 0).await.map_err(|e| explain(e, &account))?;
    let (a, f) = (id.to_string(), folder.to_string());
    cache::run((), move |c| c.remove_folder(&a, &f)).await;
    Ok(count)
}

pub async fn quota(app: &AppHandle, id: &str) -> ApiResult<Value> {
    let account = open(app, id)?;
    Backend::new(app, &account).quota().await.map_err(|e| explain(e, &account))
}

/// Test an account (saved form values or a stored account).
pub async fn test_account(app: &AppHandle, account: &Value) -> ApiResult<()> {
    let b = Backend::new(app, account);
    b.test().await.map_err(|e| explain(e, account))?;
    if matches!(b.kind, Kind::Imap | Kind::Pop3) && !account["smtp"]["host"].as_str().unwrap_or_default().is_empty() {
        super::smtp::verify(app, account).await.map_err(|e| explain(e, account))?;
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* Address book helpers                                                */
/* ------------------------------------------------------------------ */

/// People one wrote to, from the newest messages of "Sent".
pub async fn sent_recipients(app: &AppHandle, id: &str, max: usize) -> ApiResult<Vec<Addr>> {
    let account = open(app, id)?;
    let Some(sent) = folder_by_role(app, id, "sent").await? else { return Ok(Vec::new()) };
    let mut out: Vec<Addr> = Vec::new();
    let mut seen = HashSet::new();
    let (mut page, mut count) = (0, 0);
    while count < max {
        let res = Backend::new(app, &account).list_messages(&sent, page, "", Some(200)).await.map_err(|e| explain(e, &account))?;
        let messages = res["messages"].as_array().cloned().unwrap_or_default();
        if messages.is_empty() {
            break;
        }
        count += messages.len();
        for m in &messages {
            for a in m["to"].as_array().into_iter().flatten() {
                let address = a["address"].as_str().unwrap_or_default();
                if !address.is_empty() && seen.insert(address.to_lowercase()) {
                    out.push(Addr { name: a["name"].as_str().unwrap_or_default().into(), address: address.into() });
                }
            }
        }
        if messages.len() < 200 {
            break;
        }
        page += 1;
    }
    Ok(out)
}

/// Store a source in a folder (address book synchronisation, imports).
pub async fn append_raw(app: &AppHandle, id: &str, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let account = open(app, id)?;
    Backend::new(app, &account).append(folder, raw, flags).await.map_err(|e| explain(e, &account))
}

pub async fn expunge_raw(app: &AppHandle, id: &str, folder: &str, uid: &Value) -> ApiResult<()> {
    let account = open(app, id)?;
    expunge(app, &account, folder, uid).await
}

/* ------------------------------------------------------------------ */
/* Accounts changing                                                   */
/* ------------------------------------------------------------------ */

/// An account was saved: drop what belongs to the old settings.
pub async fn account_saved(app: &AppHandle, before: Option<&Value>, id: &str) {
    forget_folders(id);
    super::backend::close(id).await;
    let key = |a: &Value| {
        ["email", "username", "api", "protocol"].iter().map(|k| a[k].as_str().unwrap_or_default().to_lowercase()).collect::<Vec<_>>().join("|")
            + &a["incoming"]["host"].as_str().unwrap_or_default().to_lowercase()
    };
    if let (Some(b), Ok(after)) = (before, store(app).and_then(|s| s.account(id))) {
        if key(b) != key(&after) {
            let id = id.to_string();
            cache::run((), move |c| c.purge(&id)).await;
        }
    }
    super::watch::sync(app);
}

/// An account was deleted: forget everything of it.
pub async fn account_deleted(app: &AppHandle, id: &str) {
    forget_folders(id);
    super::backend::close(id).await;
    let id2 = id.to_string();
    cache::run((), move |c| c.purge(&id2)).await;
    super::local::purge(app, id);
    STATE.lock().offline.remove(id);
    super::watch::sync(app);
}
