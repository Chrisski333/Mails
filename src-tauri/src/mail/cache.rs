//! Local message cache with full-text search.
//!
//! * A fast start: folder lists and the newest messages of every folder
//!   are shown from the cache at once; the server is asked afterwards.
//! * Offline reading: message sources are kept, so messages that were
//!   opened or downloaded in the background can be read without a
//!   connection.
//! * Full-text search: subject, people and the text of every cached
//!   message are indexed (SQLite FTS5), so a search answers instantly,
//!   offline as well, and across all folders.
//!
//! Storage: one SQLite database, `<data>/mailcache/mailcache.db` (mode
//! 0600). The cache holds only what the servers already hold; it can be
//! switched off and deleted in the settings and is removed together with
//! an account. POP3 accounts are not cached here (local.rs keeps them).
//!
//! Message identity: (account, folder, uid). IMAP uids are only unique
//! together with the folder's UIDVALIDITY, so a folder whose UIDVALIDITY
//! changed is emptied first. Uids are stored as JSON text (numbers for
//! IMAP, strings for the APIs).

use super::mime;
use super::search::{self, Query};
use crate::error::{ApiError, ApiResult};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Largest source kept (bigger ones are fetched live).
const MAX_RAW: usize = 50 * 1024 * 1024;
/// Characters of a message's text that go into the search index.
const MAX_TEXT: usize = 200 * 1024;

/// The cache of this run.
pub struct Cache {
    dir: PathBuf,
    db: Mutex<Option<Connection>>,
}

static CACHE: OnceLock<Arc<Cache>> = OnceLock::new();

/// Set the folder of the database (once, at start).
pub fn init(dir: PathBuf) {
    let _ = CACHE.set(Arc::new(Cache { dir, db: Mutex::new(None) }));
}

pub fn get() -> Option<Arc<Cache>> {
    CACHE.get().cloned()
}

/// Run a cache operation off the async threads. A broken cache must never
/// break mail access: errors give `fallback`.
pub async fn run<T: Send + 'static>(fallback: T, f: impl FnOnce(&Cache) -> ApiResult<T> + Send + 'static) -> T {
    let Some(c) = get() else { return fallback };
    tokio::task::spawn_blocking(move || f(&c).ok())
        .await
        .ok()
        .flatten()
        .unwrap_or(fallback)
}

fn db_error(e: rusqlite::Error) -> ApiError {
    ApiError::new(format!("Cache: {e}"), "CACHE")
}

fn key(uid: &Value) -> String {
    uid.to_string()
}

fn people(s: &Value) -> String {
    std::iter::once(&s["from"])
        .chain(s["to"].as_array().into_iter().flatten())
        .map(|a| format!("{} {}", a["name"].as_str().unwrap_or_default(), a["address"].as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(" ")
}

impl Cache {
    fn file(&self) -> PathBuf {
        self.dir.join("mailcache.db")
    }

    /// The open database (created when needed).
    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> ApiResult<T> {
        let mut guard = self.db.lock();
        if guard.is_none() {
            std::fs::create_dir_all(&self.dir)?;
            let file = self.file();
            let fresh = !file.exists();
            let c = Connection::open(&file).map_err(db_error)?;
            #[cfg(unix)]
            if fresh {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
            }
            let _ = fresh;
            c.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 CREATE TABLE IF NOT EXISTS folders (account TEXT PRIMARY KEY, json TEXT NOT NULL);
                 CREATE TABLE IF NOT EXISTS boxes (account TEXT NOT NULL, folder TEXT NOT NULL, validity TEXT,
                   PRIMARY KEY (account, folder));
                 CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY,
                   account TEXT NOT NULL, folder TEXT NOT NULL, uid TEXT NOT NULL,
                   date TEXT NOT NULL, summary TEXT NOT NULL, raw BLOB, UNIQUE (account, folder, uid));
                 CREATE INDEX IF NOT EXISTS messages_by_date ON messages (account, folder, date);
                 CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5(subject, people, body,
                   tokenize = 'unicode61 remove_diacritics 2');",
            )
            .map_err(db_error)?;
            *guard = Some(c);
        }
        f(guard.as_mut().expect("open")).map_err(db_error)
    }

    /// Close the database (before deleting it).
    pub fn close(&self) {
        *self.db.lock() = None;
    }

    /* ---- folders ---- */

    pub fn save_folders(&self, account: &str, folders: &Value) -> ApiResult<()> {
        self.with(|c| c.execute("INSERT OR REPLACE INTO folders (account, json) VALUES (?1, ?2)", params![account, folders.to_string()]).map(|_| ()))
    }

    pub fn get_folders(&self, account: &str) -> ApiResult<Option<Value>> {
        let row: Option<String> = self.with(|c| {
            c.query_row("SELECT json FROM folders WHERE account = ?1", params![account], |r| r.get(0)).optional()
        })?;
        Ok(row.and_then(|j| serde_json::from_str(&j).ok()))
    }

    /* ---- lists ---- */

    /// Store one page of a listing; drop what the server no longer lists.
    pub fn save_list(&self, account: &str, folder: &str, page: u64, res: &Value) -> ApiResult<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            if let Some(validity) = res["validity"].as_str() {
                let old: Option<Option<String>> = tx
                    .query_row("SELECT validity FROM boxes WHERE account = ?1 AND folder = ?2", params![account, folder], |r| r.get(0))
                    .optional()?;
                if let Some(old) = old {
                    if old.as_deref() != Some(validity) {
                        delete_where(&tx, "account = ?1 AND folder = ?2", &[account, folder])?;
                    }
                }
                tx.execute("INSERT OR REPLACE INTO boxes (account, folder, validity) VALUES (?1, ?2, ?3)", params![account, folder, validity])?;
            }
            let messages = res["messages"].as_array().cloned().unwrap_or_default();
            for m in &messages {
                let uid = key(&m["uid"]);
                tx.execute(
                    "INSERT INTO messages (account, folder, uid, date, summary) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (account, folder, uid) DO UPDATE SET date = excluded.date, summary = excluded.summary",
                    params![account, folder, uid, m["date"].as_str().unwrap_or_default(), m.to_string()],
                )?;
                let (id, has): (i64, bool) = tx.query_row(
                    "SELECT id, raw IS NOT NULL FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3",
                    params![account, folder, uid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let indexed: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM search WHERE rowid = ?1)", params![id], |r| r.get(0))?;
                if !has && !indexed {
                    tx.execute(
                        "INSERT INTO search (rowid, subject, people, body) VALUES (?1, ?2, ?3, '')",
                        params![id, m["subject"].as_str().unwrap_or_default(), people(m)],
                    )?;
                }
            }
            if page == 0 {
                let listed: std::collections::HashSet<String> = messages.iter().map(|m| key(&m["uid"])).collect();
                let complete = messages.len() as u64 >= res["total"].as_u64().unwrap_or(0);
                let oldest = messages.iter().filter_map(|m| m["date"].as_str()).min().unwrap_or("\u{ffff}").to_string();
                let rows: Vec<(String, String)> = {
                    let mut st = tx.prepare("SELECT uid, date FROM messages WHERE account = ?1 AND folder = ?2")?;
                    st.query_map(params![account, folder], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
                };
                for (uid, date) in rows {
                    if !listed.contains(&uid) && (complete || date >= oldest) {
                        delete_where(&tx, "account = ?1 AND folder = ?2 AND uid = ?3", &[account, folder, &uid])?;
                    }
                }
            }
            tx.commit()
        })
    }

    /// One page of a cached folder, newest first.
    pub fn get_list(&self, account: &str, folder: &str, page: u64, size: Option<u64>) -> ApiResult<Value> {
        let limit = size.map_or(-1, |s| s as i64);
        let offset = size.map_or(0, |s| (page * s) as i64);
        self.with(|c| {
            let total: i64 = c.query_row("SELECT COUNT(*) FROM messages WHERE account = ?1 AND folder = ?2", params![account, folder], |r| r.get(0))?;
            let mut st = c.prepare("SELECT summary FROM messages WHERE account = ?1 AND folder = ?2 ORDER BY date DESC LIMIT ?3 OFFSET ?4")?;
            let messages: Vec<Value> = st
                .query_map(params![account, folder, limit, offset], |r| r.get::<_, String>(0))?
                .filter_map(|s| s.ok().and_then(|s| serde_json::from_str(&s).ok()))
                .collect();
            Ok(json!({ "total": total, "messages": messages, "cached": true }))
        })
    }

    /// { count, cached, bytes } of a folder.
    pub fn folder_stats(&self, account: &str, folder: &str) -> ApiResult<Value> {
        self.with(|c| {
            c.query_row(
                "SELECT COUNT(*), COUNT(raw), COALESCE(SUM(LENGTH(raw)), 0) FROM messages WHERE account = ?1 AND folder = ?2",
                params![account, folder],
                |r| Ok(json!({ "count": r.get::<_, i64>(0)?, "cached": r.get::<_, i64>(1)?, "bytes": r.get::<_, i64>(2)? })),
            )
        })
    }

    /* ---- sources ---- */

    pub fn get_raw(&self, account: &str, folder: &str, uid: &Value) -> ApiResult<Option<Vec<u8>>> {
        self.with(|c| {
            c.query_row(
                "SELECT raw FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3",
                params![account, folder, key(uid)],
                |r| r.get::<_, Option<Vec<u8>>>(0),
            )
            .optional()
            .map(Option::flatten)
        })
    }

    /// Uids (of these) without a stored source.
    pub fn missing_raw(&self, account: &str, folder: &str, uids: &[Value]) -> ApiResult<Vec<Value>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT raw IS NOT NULL FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3")?;
            let mut out = Vec::new();
            for u in uids {
                let has: Option<bool> = st.query_row(params![account, folder, key(u)], |r| r.get(0)).optional()?;
                if has != Some(true) {
                    out.push(u.clone());
                }
            }
            Ok(out)
        })
    }

    /// Store a source and index its text.
    pub fn save_raw(&self, account: &str, folder: &str, uid: &Value, raw: &[u8]) -> ApiResult<()> {
        if raw.is_empty() || raw.len() > MAX_RAW {
            return Ok(());
        }
        let parsed = mime::parse(raw);
        self.with(|c| {
            let tx = c.transaction()?;
            let row: Option<(i64, String)> = tx
                .query_row(
                    "SELECT id, summary FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3",
                    params![account, folder, key(uid)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (id, summary) = match row {
                Some((id, s)) => (id, serde_json::from_str(&s).unwrap_or(Value::Null)),
                None => {
                    let mut s = parsed.summary();
                    s["uid"] = uid.clone();
                    s["seen"] = json!(true);
                    s["flagged"] = json!(false);
                    s["answered"] = json!(false);
                    s["threadId"] = json!("");
                    tx.execute(
                        "INSERT INTO messages (account, folder, uid, date, summary) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![account, folder, key(uid), s["date"].as_str().unwrap_or_default(), s.to_string()],
                    )?;
                    (tx.last_insert_rowid(), s)
                }
            };
            tx.execute("UPDATE messages SET raw = ?1 WHERE id = ?2", params![raw, id])?;
            let body: String = parsed.text.chars().take(MAX_TEXT).collect();
            tx.execute("DELETE FROM search WHERE rowid = ?1", params![id])?;
            let subject = summary["subject"].as_str().filter(|s| !s.is_empty()).unwrap_or(&parsed.subject).to_string();
            tx.execute(
                "INSERT INTO search (rowid, subject, people, body) VALUES (?1, ?2, ?3, ?4)",
                params![id, subject, people(&summary), body],
            )?;
            tx.commit()
        })
    }

    /* ---- keeping in step ---- */

    fn update_summary(&self, account: &str, folder: &str, uid: &Value, f: impl FnOnce(&mut Value)) -> ApiResult<()> {
        self.with(|c| {
            let row: Option<(i64, String)> = c
                .query_row(
                    "SELECT id, summary FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3",
                    params![account, folder, key(uid)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((id, s)) = row {
                let mut v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
                f(&mut v);
                c.execute("UPDATE messages SET summary = ?1 WHERE id = ?2", params![v.to_string(), id])?;
            }
            Ok(())
        })
    }

    pub fn set_flags(&self, account: &str, folder: &str, uid: &Value, flags: &Value) -> ApiResult<()> {
        self.update_summary(account, folder, uid, |s| {
            for k in ["seen", "flagged", "answered"] {
                if !flags[k].is_null() {
                    s[k] = json!(crate::json::truthy(&flags[k]));
                }
            }
        })
    }

    pub fn set_tags(&self, account: &str, folder: &str, uid: &Value, tags: &[String]) -> ApiResult<()> {
        self.update_summary(account, folder, uid, |s| s["tags"] = json!(tags))
    }

    /// A message moved: the entry follows when the new uid is known.
    pub fn move_message(&self, account: &str, folder: &str, uid: &Value, target: &str, new_uid: &Value) -> ApiResult<()> {
        if new_uid.is_null() {
            return self.remove_message(account, folder, uid);
        }
        self.with(|c| {
            let row: Option<(i64, String)> = c
                .query_row(
                    "SELECT id, summary FROM messages WHERE account = ?1 AND folder = ?2 AND uid = ?3",
                    params![account, folder, key(uid)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((id, s)) = row else { return Ok(()) };
            let mut v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
            v["uid"] = new_uid.clone();
            delete_where(c, "account = ?1 AND folder = ?2 AND uid = ?3", &[account, target, &key(new_uid)])?;
            c.execute("UPDATE messages SET folder = ?1, uid = ?2, summary = ?3 WHERE id = ?4", params![target, key(new_uid), v.to_string(), id])?;
            Ok(())
        })
    }

    pub fn remove_message(&self, account: &str, folder: &str, uid: &Value) -> ApiResult<()> {
        self.with(|c| delete_where(c, "account = ?1 AND folder = ?2 AND uid = ?3", &[account, folder, &key(uid)]).map(|_| ()))
    }

    pub fn remove_folder(&self, account: &str, folder: &str) -> ApiResult<()> {
        self.with(|c| {
            delete_where(c, "account = ?1 AND folder = ?2", &[account, folder])?;
            c.execute("DELETE FROM boxes WHERE account = ?1 AND folder = ?2", params![account, folder]).map(|_| ())
        })
    }

    /// Forget folders that no longer exist on the server.
    pub fn prune_folders(&self, account: &str, existing: &[String]) -> ApiResult<()> {
        let folders: Vec<String> = self.with(|c| {
            let mut st = c.prepare("SELECT DISTINCT folder FROM messages WHERE account = ?1")?;
            st.query_map(params![account], |r| r.get(0))?.collect()
        })?;
        for f in folders.iter().filter(|f| !existing.contains(f)) {
            self.remove_folder(account, f)?;
        }
        Ok(())
    }

    /// Forget everything of an account.
    pub fn purge(&self, account: &str) -> ApiResult<()> {
        if self.db.lock().is_none() && !self.file().exists() {
            return Ok(());
        }
        self.with(|c| {
            let tx = c.transaction()?;
            delete_where(&tx, "account = ?1", &[account])?;
            tx.execute("DELETE FROM boxes WHERE account = ?1", params![account])?;
            tx.execute("DELETE FROM folders WHERE account = ?1", params![account])?;
            tx.commit()
        })
    }

    /// Delete the whole cache.
    pub fn clear(&self) {
        self.close();
        for f in ["mailcache.db", "mailcache.db-wal", "mailcache.db-shm"] {
            let _ = std::fs::remove_file(self.dir.join(f));
        }
    }

    /// { messages, offline, bytes }.
    pub fn stats(&self) -> ApiResult<Value> {
        if self.db.lock().is_none() && !self.file().exists() {
            return Ok(json!({ "messages": 0, "offline": 0, "bytes": 0 }));
        }
        let bytes: u64 = ["mailcache.db", "mailcache.db-wal"].iter().filter_map(|f| std::fs::metadata(self.dir.join(f)).ok()).map(|m| m.len()).sum();
        self.with(|c| {
            let n: i64 = c.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            let off: i64 = c.query_row("SELECT COUNT(*) FROM messages WHERE raw IS NOT NULL", [], |r| r.get(0))?;
            Ok(json!({ "messages": n, "offline": off, "bytes": bytes }))
        })
    }

    /* ---- search, smart mailboxes, history ---- */

    /// Search cached messages (search operators allowed).
    pub fn search(&self, accounts: &[String], text: &str, folder: Option<&str>, limit: usize) -> ApiResult<Vec<Value>> {
        let q = search::parse(text);
        if q.is_empty() || accounts.is_empty() {
            return Ok(Vec::new());
        }
        let mut sql_params: Vec<rusqlite::types::Value> = accounts.iter().map(|a| a.clone().into()).collect();
        let mut wh = vec![format!("m.account IN ({})", vec!["?"; accounts.len()].join(","))];
        if let Some(f) = folder {
            wh.push("m.folder = ?".into());
            sql_params.push(f.to_string().into());
        }
        summary_conditions(&q, &mut wh, &mut sql_params);
        let fts = fts_of(&q);
        self.with(|c| {
            let sql = if fts.is_empty() {
                format!("SELECT m.account, m.folder, m.summary FROM messages m WHERE {} ORDER BY m.date DESC LIMIT ?", wh.join(" AND "))
            } else {
                sql_params.insert(0, fts.clone().into());
                format!(
                    "SELECT m.account, m.folder, m.summary FROM search JOIN messages m ON m.id = search.rowid
                     WHERE search MATCH ? AND {} ORDER BY m.date DESC LIMIT ?",
                    wh.join(" AND ")
                )
            };
            sql_params.push((limit as i64).into());
            rows_with_account(c, &sql, sql_params)
        })
    }

    /// Smart mailboxes over cached accounts: (account id, folders to skip).
    pub fn smart_list(&self, accounts: &[(String, Vec<String>)], kind: &str, since: &str, tag: &Value, limit: usize) -> ApiResult<Vec<Value>> {
        let cond = match kind {
            "unread" => "json_extract(summary, '$.seen') = 0",
            "flagged" => "json_extract(summary, '$.flagged') = 1",
            "today" => "date >= ?",
            "attachments" => "json_extract(summary, '$.hasAttachments') = 1",
            "tag" => "EXISTS (SELECT 1 FROM json_each(summary, '$.tags') WHERE lower(json_each.value) IN (?, ?))",
            _ => return Ok(Vec::new()),
        };
        if accounts.is_empty() {
            return Ok(Vec::new());
        }
        let (parts, mut p) = account_parts(accounts);
        match kind {
            "today" => p.push(since.to_string().into()),
            "tag" => {
                p.push(tag["keyword"].as_str().unwrap_or_default().to_lowercase().into());
                p.push(tag["name"].as_str().unwrap_or_default().to_lowercase().into());
            }
            _ => {}
        }
        p.push((limit as i64).into());
        let sql = format!("SELECT account, folder, summary FROM messages WHERE ({parts}) AND {cond} ORDER BY date DESC LIMIT ?");
        self.with(|c| rows_with_account(c, &sql, p))
    }

    /// Ids of the newest cached messages for the system search index.
    pub fn index_ids(&self, accounts: &[(String, Vec<String>)], limit: usize) -> ApiResult<Vec<i64>> {
        if accounts.is_empty() {
            return Ok(Vec::new());
        }
        let (parts, mut p) = account_parts(accounts);
        p.push((limit.max(1) as i64).into());
        let sql = format!("SELECT id FROM messages WHERE {parts} ORDER BY date DESC LIMIT ?");
        self.with(|c| {
            let mut st = c.prepare(&sql)?;
            let rows = st.query_map(params_from_iter(p), |r| r.get::<_, i64>(0))?;
            Ok(rows.filter_map(Result::ok).collect())
        })
    }

    /// One message for the system search index: account, folder, uid
    /// (JSON), summary (JSON) and text.
    pub fn index_row(&self, id: i64) -> ApiResult<Option<(String, String, String, String, String)>> {
        self.with(|c| {
            let mut st = c.prepare_cached(
                "SELECT m.account, m.folder, m.uid, m.summary, coalesce(s.body, '') FROM messages m LEFT JOIN search s ON s.rowid = m.id WHERE m.id = ?",
            )?;
            let mut rows = st.query([id])?;
            Ok(match rows.next()? {
                Some(r) => Some((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                None => None,
            })
        })
    }

    /// Cached messages from or to some addresses.
    pub fn contact_history(&self, accounts: &[(String, Vec<String>)], addresses: &[String], limit: usize) -> ApiResult<Vec<Value>> {
        let mut wanted: Vec<String> = addresses.iter().map(|a| a.trim().to_lowercase()).filter(|a| a.contains('@')).collect();
        wanted.sort();
        wanted.dedup();
        wanted.truncate(50);
        if accounts.is_empty() || wanted.is_empty() {
            return Ok(Vec::new());
        }
        let (parts, mut p) = account_parts(accounts);
        let list = vec!["?"; wanted.len()].join(",");
        p.extend(wanted.iter().map(|w| rusqlite::types::Value::from(w.clone())));
        p.extend(wanted.iter().map(|w| rusqlite::types::Value::from(w.clone())));
        p.push((limit.clamp(1, 2000) as i64).into());
        let sql = format!(
            "SELECT account, folder, summary FROM messages WHERE ({parts})
               AND (lower(json_extract(summary, '$.from.address')) IN ({list})
                 OR EXISTS (SELECT 1 FROM json_each(summary, '$.to') WHERE lower(json_extract(json_each.value, '$.address')) IN ({list})))
             ORDER BY date DESC LIMIT ?"
        );
        self.with(|c| rows_with_account(c, &sql, p))
    }
}

/// Delete messages (and their index entries) matching a condition.
fn delete_where(c: &Connection, cond: &str, p: &[&str]) -> rusqlite::Result<usize> {
    let ids: Vec<i64> = {
        let mut st = c.prepare(&format!("SELECT id FROM messages WHERE {cond}"))?;
        st.query_map(params_from_iter(p.iter()), |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    for id in &ids {
        c.execute("DELETE FROM search WHERE rowid = ?1", params![id])?;
        c.execute("DELETE FROM messages WHERE id = ?1", params![id])?;
    }
    Ok(ids.len())
}

fn account_parts(accounts: &[(String, Vec<String>)]) -> (String, Vec<rusqlite::types::Value>) {
    let mut parts = Vec::new();
    let mut p: Vec<rusqlite::types::Value> = Vec::new();
    for (id, exclude) in accounts {
        if exclude.is_empty() {
            parts.push("(account = ?)".to_string());
        } else {
            parts.push(format!("(account = ? AND folder NOT IN ({}))", vec!["?"; exclude.len()].join(",")));
        }
        p.push(id.clone().into());
        p.extend(exclude.iter().map(|f| rusqlite::types::Value::from(f.clone())));
    }
    (parts.join(" OR "), p)
}

fn rows_with_account(c: &Connection, sql: &str, p: Vec<rusqlite::types::Value>) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare(sql)?;
    let rows = st.query_map(params_from_iter(p), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    Ok(rows
        .filter_map(Result::ok)
        .filter_map(|(a, f, s)| {
            let mut v: Value = serde_json::from_str(&s).ok()?;
            v["accountId"] = json!(a);
            v["folder"] = json!(f);
            Some(v)
        })
        .collect())
}

/// A word or phrase as FTS5 prefix term, protected by quotes.
fn fts_term(w: &str) -> String {
    format!("\"{}\"*", w.replace('"', ""))
}

/// The FTS5 part of a query: words anywhere, subject: and body: in their
/// column (senders and recipients are compared in SQL).
fn fts_of(q: &Query) -> String {
    let mut parts = Vec::new();
    for t in &q.text {
        let words: Vec<&str> = t.split_whitespace().collect();
        if words.len() > 1 {
            parts.push(format!("\"{}\"", words.join(" ").replace('"', "")));
        } else if let Some(w) = words.first() {
            parts.push(fts_term(w));
        }
    }
    parts.extend(q.subject.iter().map(|w| format!("subject : {}", fts_term(w))));
    parts.extend(q.body.iter().map(|w| format!("body : {}", fts_term(w))));
    parts.join(" ")
}

fn like(w: &str) -> String {
    let escaped: String = w.to_lowercase().chars().flat_map(|c| if "\\%_".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
    format!("%{escaped}%")
}

/// SQL conditions on the summary for senders, recipients, flags, dates, size.
fn summary_conditions(q: &Query, wh: &mut Vec<String>, p: &mut Vec<rusqlite::types::Value>) {
    for w in &q.from {
        wh.push("lower(coalesce(json_extract(m.summary, '$.from.name'), '') || ' ' || coalesce(json_extract(m.summary, '$.from.address'), '')) LIKE ? ESCAPE '\\'".into());
        p.push(like(w).into());
    }
    for w in &q.to {
        wh.push("EXISTS (SELECT 1 FROM json_each(m.summary, '$.to') WHERE lower(coalesce(json_extract(json_each.value, '$.name'), '') || ' ' || coalesce(json_extract(json_each.value, '$.address'), '')) LIKE ? ESCAPE '\\')".into());
        p.push(like(w).into());
    }
    for (v, path) in [(q.seen, "$.seen"), (q.flagged, "$.flagged"), (q.answered, "$.answered")] {
        if let Some(v) = v {
            wh.push(format!("coalesce(json_extract(m.summary, '{path}'), 0) = {}", v as i32));
        }
    }
    if q.attachment {
        wh.push("json_extract(m.summary, '$.hasAttachments') = 1".into());
    }
    if !q.after.is_empty() {
        wh.push("m.date >= ?".into());
        p.push(mime::iso_from_ms(search::day_start_ms(&q.after)).into());
    }
    if !q.before.is_empty() {
        wh.push("m.date < ?".into());
        p.push(mime::iso_from_ms(search::day_start_ms(&q.before)).into());
    }
    if q.larger > 0 {
        wh.push("coalesce(json_extract(m.summary, '$.size'), 0) > ?".into());
        p.push((q.larger as i64).into());
    }
    if q.smaller > 0 {
        wh.push("coalesce(json_extract(m.summary, '$.size'), 0) < ?".into());
        p.push((q.smaller as i64).into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_search_and_sources() {
        let dir = std::env::temp_dir().join(format!("mails-cache-test-{}", uuid::Uuid::new_v4()));
        let c = Cache { dir: dir.clone(), db: Mutex::new(None) };
        let res = json!({ "total": 2, "validity": "7", "messages": [
            { "uid": 2, "subject": "Invoice March", "from": { "name": "Anna", "address": "anna@example.org" }, "to": [], "date": "2026-03-02T10:00:00.000Z", "seen": false, "hasAttachments": true },
            { "uid": 1, "subject": "Hello", "from": { "name": "Bob", "address": "bob@example.net" }, "to": [{ "name": "", "address": "me@example.com" }], "date": "2026-03-01T10:00:00.000Z", "seen": true }
        ]});
        c.save_list("a1", "INBOX", 0, &res).unwrap();
        assert_eq!(c.get_list("a1", "INBOX", 0, Some(50)).unwrap()["total"], 2);
        let found = c.search(&["a1".into()], "invoice", None, 50).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["accountId"], "a1");
        assert_eq!(c.search(&["a1".into()], "from:bob", None, 50).unwrap().len(), 1);
        assert_eq!(c.smart_list(&[("a1".into(), vec![])], "unread", "", &Value::Null, 50).unwrap().len(), 1);
        assert_eq!(c.contact_history(&[("a1".into(), vec![])], &["me@example.com".into()], 50).unwrap().len(), 1);
        c.save_raw("a1", "INBOX", &json!(1), b"Subject: Hello\r\n\r\nThe secret word is pumpernickel\r\n").unwrap();
        assert!(c.get_raw("a1", "INBOX", &json!(1)).unwrap().is_some());
        assert_eq!(c.search(&["a1".into()], "pumpernick", None, 50).unwrap().len(), 1);
        c.move_message("a1", "INBOX", &json!(1), "Archive", &json!(9)).unwrap();
        assert!(c.get_raw("a1", "Archive", &json!(9)).unwrap().is_some());
        // A new validity empties the folder.
        c.save_list("a1", "INBOX", 0, &json!({ "total": 0, "validity": "8", "messages": [] })).unwrap();
        assert_eq!(c.get_list("a1", "INBOX", 0, Some(50)).unwrap()["total"], 0);
        assert_eq!(c.stats().unwrap()["offline"], 1);
        c.clear();
        let _ = std::fs::remove_dir_all(dir);
    }
}
