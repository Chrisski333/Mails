//! Outlook data files (.pst): import with Microsoft's `outlook-pst` crate
//! (read.rs) and export with an own writer (ndb.rs: node database,
//! ltp.rs: heaps, property and table contexts, write.rs: folders and
//! messages), after Microsoft's open specification [MS-PST].
//!
//! The channels "pst:pick", "pst:import", "pst:cancel" and "pst:close" live
//! here too: the chosen file stays on this side, the window only sees its
//! folders.

pub mod ltp;
pub mod ndb;
pub mod read;
pub mod write;

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// An export target that writes an Outlook data file.
pub struct Writer {
    path: PathBuf,
    inner: Option<write::PstExport>,
}

impl Writer {
    pub fn create(path: &Path, store_name: &str) -> ApiResult<Self> {
        Ok(Self { path: path.to_path_buf(), inner: Some(write::PstExport::create(path, store_name)?) })
    }
}

impl super::impex::Sink for Writer {
    fn folder(&mut self, parent: Option<u64>, name: &str) -> ApiResult<u64> {
        let w = self.inner.as_mut().ok_or_else(|| ApiError::msg("File closed"))?;
        Ok(w.add_folder(parent.map(|p| p as u32), name) as u64)
    }
    fn write(&mut self, folder: Option<u64>, raw: &[u8], _from: &str, date_ms: i64, flags: &Value) -> ApiResult<()> {
        let w = self.inner.as_mut().ok_or_else(|| ApiError::msg("File closed"))?;
        let folder = match folder {
            Some(f) => f as u32,
            None => w.add_folder(None, "Mails"),
        };
        w.add_message(folder, raw, flags, date_ms)
    }
    fn close(mut self: Box<Self>, abort: bool) -> ApiResult<()> {
        let w = self.inner.take();
        let result = match (w, abort) {
            (Some(w), false) => w.finish().map(|_| ()),
            _ => Ok(()),
        };
        if abort || result.is_err() {
            let _ = std::fs::remove_file(&self.path);
        }
        result
    }
}

/* ------------------------------------------------------------------ */
/* Import channels                                                     */
/* ------------------------------------------------------------------ */

/// The file chosen with "pst:pick".
static PICKED: Mutex<Option<PathBuf>> = Mutex::new(None);
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Run on a thread of its own (the reader is not thread-safe).
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> ApiResult<T> + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::msg(e.to_string()))?
}

/// The path of a folder below `parent` with this name, if it exists.
fn child_folder(folders: &[Value], parent: &str, name: &str) -> Option<String> {
    let mut stack: Vec<String> = Vec::new();
    for f in folders {
        let depth = f["depth"].as_u64().unwrap_or(0) as usize;
        stack.truncate(depth);
        let up = if depth > 0 { stack.get(depth - 1).cloned().unwrap_or_default() } else { String::new() };
        let path = f["path"].as_str().unwrap_or_default().to_string();
        if up == parent && f["name"] == name {
            return Some(path);
        }
        stack.push(path);
    }
    None
}

async fn import(ctx: &Ctx, account: &str, plan: &Value) -> ApiResult<Value> {
    let file = PICKED.lock().clone().ok_or_else(|| ApiError::new("No Outlook data file is open", "NOT_PST"))?;
    CANCELLED.store(false, Ordering::SeqCst);
    let app = ctx.app.clone();
    let clean = |s: &str| s.replace(['/', '\\'], "-").trim().chars().take(200).collect::<String>();
    let chosen: Vec<(u32, Vec<String>, u64)> = plan["folders"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|f| {
            let id = f["id"].as_str()?.parse().ok()?;
            let path: Vec<String> = f["path"].as_array()?.iter().filter_map(|n| n.as_str().map(str::to_string)).collect();
            (!path.is_empty() && path.iter().all(|n| !n.trim().is_empty())).then(|| (id, path, f["count"].as_u64().unwrap_or(0)))
        })
        .collect();
    let total: u64 = chosen.iter().map(|c| c.2).sum();
    let mut result = json!({ "messages": 0, "duplicates": 0, "failed": 0, "contacts": 0, "cancelled": false });
    let add = |r: &mut Value, k: &str| r[k] = json!(r[k].as_u64().unwrap_or(0) + 1);

    // Folders: created on demand, existing ones are used again.
    let mut folders = super::service::list_folders(&app, account).await?;
    let mut created: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let top = Some(clean(plan["target"].as_str().unwrap_or_default())).filter(|s| !s.is_empty()).unwrap_or_else(|| "Outlook".into());
    let mut done = 0u64;
    for (folder_id, path, _) in &chosen {
        if CANCELLED.load(Ordering::SeqCst) {
            result["cancelled"] = json!(true);
            break;
        }
        // Make sure the target folder and its parents exist.
        let names: Vec<String> = std::iter::once(top.clone()).chain(path.iter().map(|n| Some(clean(n)).filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into()))).collect();
        let mut parent = String::new();
        for i in 1..=names.len() {
            let key = names[..i].join("\0");
            if let Some(p) = created.get(&key) {
                parent = p.clone();
                continue;
            }
            let name = &names[i - 1];
            let p = match child_folder(&folders, &parent, name) {
                Some(p) => p,
                None => {
                    let made = super::service::create_folder(&app, account, &parent, name).await;
                    folders = super::service::list_folders(&app, account).await?;
                    match (made, child_folder(&folders, &parent, name)) {
                        (Ok(p), _) => p,
                        (Err(_), Some(p)) => p,
                        (Err(e), None) => return Err(e),
                    }
                }
            };
            created.insert(key, p.clone());
            parent = p;
        }
        let target = parent;
        // Message-IDs already in the folder (an earlier, interrupted import).
        let mut known = std::collections::HashSet::new();
        for page in 0.. {
            let Ok(listing) = super::service::list_messages(&app, account, &target, page, "").await else { break };
            let list = listing["messages"].as_array().cloned().unwrap_or_default();
            for m in &list {
                if let Some(id) = m["messageId"].as_str().filter(|s| !s.is_empty()) {
                    known.insert(id.to_string());
                }
            }
            if list.is_empty() || (page + 1) * list.len() as u64 >= listing["total"].as_u64().unwrap_or(0) {
                break;
            }
        }
        // The reader runs on its own thread and hands messages over one by one.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<read::Item>>(8);
        let (file2, fid) = (file.clone(), *folder_id);
        let reader = tokio::task::spawn_blocking(move || -> ApiResult<()> {
            let pst = read::Pst::open(&file2)?;
            read::messages(&pst, fid, &mut |item| tx.blocking_send(item).is_ok())
        });
        let label = path.last().cloned().unwrap_or_default();
        while let Some(item) = rx.recv().await {
            if CANCELLED.load(Ordering::SeqCst) {
                result["cancelled"] = json!(true);
                break;
            }
            done += 1;
            match item {
                None => add(&mut result, "failed"),
                Some(item) => {
                    let id = item.message_id.trim().to_string();
                    if !id.is_empty() && known.contains(&id) {
                        add(&mut result, "duplicates");
                    } else {
                        match super::service::append_raw(&app, account, &target, &item.raw, &item.flags).await {
                            Ok(_) => {
                                add(&mut result, "messages");
                                if !id.is_empty() {
                                    known.insert(id);
                                }
                            }
                            Err(e) if e.code == "OFFLINE" => return Err(e),
                            Err(_) => add(&mut result, "failed"),
                        }
                    }
                }
            }
            ctx.emit("pst:progress", json!({ "done": done.min(total), "total": total, "folder": label }));
        }
        drop(rx);
        let _ = reader.await;
    }
    if crate::json::truthy(&plan["contacts"]) && result["cancelled"] != true {
        let list = blocking(move || read::contacts(&read::Pst::open(&file)?)).await?;
        if !list.is_empty() {
            let r = crate::contacts::book(&app).import(&list)?;
            result["contacts"] = json!(r["added"].as_u64().unwrap_or(0) + r["updated"].as_u64().unwrap_or(0));
            crate::windows::to_all(&app, "contacts:changed", Value::Null);
        }
    }
    Ok(result)
}

/// The "pst:*" channels.
pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult<Value> {
    match channel {
        "pst:pick" => {
            let Some(file) = crate::system::open_dialog(ctx, Some(("Outlook (.pst, .ost)", &["pst", "ost"]))).await else { return Ok(Value::Null) };
            *PICKED.lock() = None;
            let f = file.clone();
            let info = blocking(move || read::summary(&read::Pst::open(&f)?)).await.map_err(|e| ApiError::new(e.message, "NOT_PST"))?;
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            *PICKED.lock() = Some(file);
            Ok(json!({ "file": name, "name": info["name"], "folders": info["folders"], "contacts": info["contacts"] }))
        }
        "pst:import" => {
            let r = import(ctx, &ctx.str(0), &ctx.arg(1)).await;
            *PICKED.lock() = None;
            r
        }
        "pst:cancel" => {
            CANCELLED.store(true, Ordering::SeqCst);
            Ok(json!(true))
        }
        "pst:close" => {
            *PICKED.lock() = None;
            Ok(json!(true))
        }
        _ => Err(ApiError::new(format!("Unknown channel {channel}"), "UNKNOWN_CHANNEL")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::impex::Sink;

    /// Export two messages, then read the file back with Microsoft's crate.
    #[test]
    fn export_reads_back() {
        let dir = std::env::temp_dir().join(format!("mails-pst-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("out.pst");
        let mut w: Box<dyn Sink> = Box::new(Writer::create(&file, "Test").unwrap());
        let top = w.folder(None, "Archive").unwrap();
        let sub = w.folder(Some(top), "Work").unwrap();
        let big = "x".repeat(20_000);
        let raw1 = format!(
            "From: Anna <anna@example.org>\r\nTo: Ben <ben@example.org>\r\nSubject: Hello\r\nMessage-ID: <1@example.org>\r\nDate: Mon, 1 Jan 2024 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nHi {big}\r\n--b\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0x\r\n--b--\r\n"
        );
        w.write(Some(sub), raw1.as_bytes(), "", 0, &json!({ "seen": true, "flagged": true })).unwrap();
        for i in 0..300 {
            let raw = format!("From: c@example.org\r\nSubject: Nr {i}\r\nMessage-ID: <n{i}@example.org>\r\n\r\nBody {i}\r\n");
            w.write(Some(top), raw.as_bytes(), "", 0, &json!({})).unwrap();
        }
        w.close(false).unwrap();

        let pst = read::Pst::open(&file).unwrap();
        assert_eq!(pst.name(), "Test");
        let all = read::all_folders(&pst).unwrap();
        let archive = all.iter().find(|f| f.names.last().map(String::as_str) == Some("Archive")).expect("Archive");
        let work = all.iter().find(|f| f.names.last().map(String::as_str) == Some("Work")).expect("Work");
        assert_eq!(archive.count, 300);
        assert_eq!(work.count, 1);
        let mut got = Vec::new();
        read::messages(&pst, work.id, &mut |m| {
            got.push(m.expect("readable"));
            true
        })
        .unwrap();
        assert_eq!(got.len(), 1);
        let parsed = crate::mail::mime::parse(&got[0].raw);
        assert_eq!(parsed.subject, "Hello");
        assert_eq!(parsed.to[0].address, "ben@example.org");
        assert!(parsed.text.contains(&big));
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].content, b"%PDF-1");
        assert_eq!(got[0].flags["flagged"], true);
        assert_eq!(got[0].flags["seen"], true);
        let mut n = 0;
        read::messages(&pst, archive.id, &mut |m| {
            assert!(m.is_some());
            n += 1;
            true
        })
        .unwrap();
        assert_eq!(n, 300);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
