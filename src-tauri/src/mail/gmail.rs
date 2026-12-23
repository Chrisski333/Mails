//! Gmail through the Gmail API. Folders are labels (system labels such as
//! INBOX, SENT, TRASH and the user's own); message uids are Gmail ids,
//! which do not change when labels change. Messages are read and sent as
//! MIME (format=raw, messages/send).

use super::http::{Api, Body, call, enc};
use super::mime;
use crate::error::ApiResult;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use futures_util::StreamExt;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tauri::AppHandle;

const BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const MAX_RESULTS: u64 = 500;
/// Trash folder of the API.
pub const TRASH: &str = "TRASH";
/// System labels shown as folders, in this order.
const SYSTEM: [(&str, &str); 6] =
    [("INBOX", "inbox"), ("STARRED", "flagged"), ("SENT", "sent"), ("DRAFT", "drafts"), ("SPAM", "junk"), ("TRASH", "trash")];

fn system_role(id: &str) -> Option<&'static str> {
    SYSTEM.iter().find(|(l, _)| *l == id).map(|(_, r)| *r)
}

async fn req(app: &AppHandle, account: &Value, method: Method, path: &str, body: Option<Value>) -> ApiResult<Value> {
    let body = body.map_or(Body::None, Body::Json);
    Ok(call(app, account, Api::Gmail, method, &format!("{BASE}{path}"), body).await?.json())
}

async fn get(app: &AppHandle, account: &Value, path: &str) -> ApiResult<Value> {
    req(app, account, Method::GET, path, None).await
}

pub async fn list_folders(app: &AppHandle, account: &Value) -> ApiResult<Vec<Value>> {
    let labels = get(app, account, "/labels").await?;
    let shown: Vec<Value> = labels["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| system_role(l["id"].as_str().unwrap_or_default()).is_some() || l["type"] == "user")
        .cloned()
        .collect();
    // Counts need one request per label (five at a time).
    let details: Vec<Value> = futures_util::stream::iter(shown)
        .map(|l| async move { get(app, account, &format!("/labels/{}", enc(l["id"].as_str().unwrap_or_default()))).await.unwrap_or(l) })
        .buffered(5)
        .collect()
        .await;
    let mut out: Vec<Value> = details
        .iter()
        .map(|l| {
            let id = l["id"].as_str().unwrap_or_default();
            let name = l["name"].as_str().unwrap_or(id);
            let role = system_role(id);
            json!({
                "path": id,
                "name": if role.is_some() { id } else { name.rsplit('/').next().unwrap_or(name) },
                "fullName": name,
                "role": role.unwrap_or("folder"),
                "unseen": if id == "SENT" || id == "DRAFT" { 0 } else { l["messagesUnread"].as_u64().unwrap_or(0) },
                "total": l["messagesTotal"].as_u64().unwrap_or(0),
                "depth": if role.is_some() { 0 } else { name.matches('/').count() },
            })
        })
        .collect();
    let rank = |p: &str| SYSTEM.iter().position(|(l, _)| *l == p).unwrap_or(99);
    out.sort_by(|a, b| {
        let (pa, pb) = (a["path"].as_str().unwrap_or_default(), b["path"].as_str().unwrap_or_default());
        if rank(pa) < 99 || rank(pb) < 99 {
            rank(pa).cmp(&rank(pb))
        } else {
            a["fullName"].as_str().unwrap_or_default().to_lowercase().cmp(&b["fullName"].as_str().unwrap_or_default().to_lowercase())
        }
    });
    Ok(out)
}

/// Names of the user's labels by id (kept for a minute).
static LABELS: LazyLock<Mutex<HashMap<String, (Instant, HashMap<String, String>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

async fn user_labels(app: &AppHandle, account: &Value, fresh: bool) -> ApiResult<HashMap<String, String>> {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    if !fresh {
        if let Some((at, m)) = LABELS.lock().get(&id) {
            if at.elapsed() < Duration::from_secs(60) {
                return Ok(m.clone());
            }
        }
    }
    let labels = get(app, account, "/labels").await?;
    let map: HashMap<String, String> = labels["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|l| l["type"] == "user")
        .filter_map(|l| Some((l["id"].as_str()?.to_string(), l["name"].as_str()?.to_string())))
        .collect();
    LABELS.lock().insert(id, (Instant::now(), map.clone()));
    Ok(map)
}

fn summary(msg: &Value, names: &HashMap<String, String>) -> Value {
    // The header lines Gmail returns, read like a real header block.
    let block: String = msg["payload"]["headers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| format!("{}: {}\r\n", h["name"].as_str().unwrap_or_default(), h["value"].as_str().unwrap_or_default()))
        .collect();
    let p = mime::parse_headers(format!("{block}\r\n").as_bytes());
    let labels: Vec<&str> = msg["labelIds"].as_array().into_iter().flatten().filter_map(|l| l.as_str()).collect();
    let date_ms = msg["internalDate"].as_str().and_then(|d| d.parse::<i64>().ok()).unwrap_or_else(crate::json::now_ms);
    json!({
        "uid": msg["id"],
        "subject": p.subject,
        "from": p.from.first().map(mime::Addr::to_json).unwrap_or_else(|| json!({})),
        "to": mime::addrs_json(&p.to),
        "date": mime::iso_from_ms(date_ms),
        "seen": !labels.contains(&"UNREAD"),
        "flagged": labels.contains(&"STARRED"),
        "answered": false,
        "size": msg["sizeEstimate"].as_u64().unwrap_or(0),
        "hasAttachments": msg["payload"]["mimeType"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("multipart/mixed")),
        "priority": p.priority(),
        "messageId": p.message_id,
        "inReplyTo": p.in_reply_to,
        "threadId": msg["threadId"].as_str().unwrap_or_default(),
        "tags": labels.iter().filter_map(|l| names.get(*l)).collect::<Vec<_>>(),
    })
}

/// Gmail pages with tokens: the token of each page is remembered.
static PAGE_TOKENS: LazyLock<Mutex<HashMap<String, Vec<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn list_messages(app: &AppHandle, account: &Value, folder: &str, page: u64, query: &str, page_size: Option<u64>) -> ApiResult<Value> {
    let all = page_size.is_none();
    if all && page > 0 {
        return Ok(json!({ "total": 0, "messages": [] }));
    }
    let q = if query.is_empty() { String::new() } else { super::search::parse(query).to_gmail() };
    let base = format!(
        "/messages?maxResults={}&labelIds={}{}{}",
        page_size.map_or(MAX_RESULTS, |s| s.min(MAX_RESULTS)),
        enc(folder),
        if q.is_empty() { String::new() } else { format!("&q={}", enc(&q)) },
        if folder == "TRASH" || folder == "SPAM" { "&includeSpamTrash=true" } else { "" }
    );
    let mut ids: Vec<String> = Vec::new();
    let mut res = Value::Null;
    if all {
        let mut token = String::new();
        loop {
            res = get(app, account, &format!("{base}{}", if token.is_empty() { String::new() } else { format!("&pageToken={}", enc(&token)) })).await?;
            ids.extend(res["messages"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)));
            token = res["nextPageToken"].as_str().unwrap_or_default().to_string();
            if token.is_empty() {
                break;
            }
        }
    } else {
        let key = format!("{}|{folder}|{q}|{}", account["id"].as_str().unwrap_or_default(), page_size.unwrap_or(0));
        let mut tokens = PAGE_TOKENS.lock().get(&key).cloned().unwrap_or_else(|| vec![String::new()]);
        let first = if page == 0 { 0 } else { page.min(tokens.len() as u64 - 1) };
        for p in first..=page {
            let tok = tokens.get(p as usize).cloned().unwrap_or_default();
            if p > 0 && tok.is_empty() {
                return Ok(json!({ "total": 0, "messages": [] }));
            }
            res = get(app, account, &format!("{base}{}", if tok.is_empty() { String::new() } else { format!("&pageToken={}", enc(&tok)) })).await?;
            let next = res["nextPageToken"].as_str().unwrap_or_default().to_string();
            if tokens.len() <= p as usize + 1 {
                tokens.resize(p as usize + 2, String::new());
            }
            tokens[p as usize + 1] = next;
        }
        PAGE_TOKENS.lock().insert(key, tokens);
        ids = res["messages"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)).collect();
    }
    let meta = "?format=metadata&metadataHeaders=Subject&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Date\
        &metadataHeaders=Message-ID&metadataHeaders=In-Reply-To&metadataHeaders=X-Priority&metadataHeaders=Importance\
        &metadataHeaders=Priority&metadataHeaders=X-MSMail-Priority";
    let messages: Vec<Value> = futures_util::stream::iter(ids)
        .map(|id| async move { get(app, account, &format!("/messages/{id}{meta}")).await })
        .buffered(8)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<ApiResult<_>>()?;
    let mut total = res["resultSizeEstimate"].as_u64().unwrap_or(messages.len() as u64);
    if all {
        total = messages.len() as u64;
    } else if q.is_empty() {
        if let Ok(label) = get(app, account, &format!("/labels/{}", enc(folder))).await {
            total = label["messagesTotal"].as_u64().unwrap_or(total);
        }
    }
    let names = user_labels(app, account, false).await.unwrap_or_default();
    Ok(json!({ "total": total, "messages": messages.iter().map(|m| summary(m, &names)).collect::<Vec<_>>() }))
}

pub async fn raw_message(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<Vec<u8>> {
    let msg = get(app, account, &format!("/messages/{}?format=raw", enc(uid.as_str().unwrap_or_default()))).await?;
    let data = msg["raw"].as_str().unwrap_or_default().trim_end_matches('=');
    B64URL.decode(data).map_err(|e| crate::error::ApiError::msg(e.to_string()))
}

async fn modify(app: &AppHandle, account: &Value, uid: &str, add: &[String], remove: &[String]) -> ApiResult<()> {
    req(app, account, Method::POST, &format!("/messages/{}/modify", enc(uid)), Some(json!({ "addLabelIds": add, "removeLabelIds": remove })))
        .await
        .map(|_| ())
}

pub async fn set_flags(app: &AppHandle, account: &Value, uid: &Value, flags: &Value) -> ApiResult<()> {
    let (mut add, mut remove) = (Vec::new(), Vec::new());
    if !flags["seen"].is_null() {
        if crate::json::truthy(&flags["seen"]) { &mut remove } else { &mut add }.push("UNREAD".to_string());
    }
    if !flags["flagged"].is_null() {
        if crate::json::truthy(&flags["flagged"]) { &mut add } else { &mut remove }.push("STARRED".to_string());
    }
    if !add.is_empty() || !remove.is_empty() {
        modify(app, account, uid.as_str().unwrap_or_default(), &add, &remove).await?;
    }
    Ok(())
}

/// Tags are the user's labels (created when missing).
pub async fn set_tags(app: &AppHandle, account: &Value, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
    let uid = uid.as_str().unwrap_or_default();
    let mut names = user_labels(app, account, true).await?;
    let id_of = |names: &HashMap<String, String>, name: &str| names.iter().find(|(_, n)| n.eq_ignore_ascii_case(name)).map(|(id, _)| id.clone());
    let mut add_ids = Vec::new();
    for t in add {
        let Some(name) = t["name"].as_str().filter(|n| !n.is_empty()) else { continue };
        let id = match id_of(&names, name) {
            Some(id) => id,
            None => {
                let created = req(
                    app,
                    account,
                    Method::POST,
                    "/labels",
                    Some(json!({ "name": name, "labelListVisibility": "labelShow", "messageListVisibility": "show" })),
                )
                .await?;
                names = user_labels(app, account, true).await?;
                created["id"].as_str().unwrap_or_default().to_string()
            }
        };
        add_ids.push(id);
    }
    let remove_ids: Vec<String> = remove.iter().filter_map(|t| t["name"].as_str()).filter_map(|n| id_of(&names, n)).collect();
    if !add_ids.is_empty() || !remove_ids.is_empty() {
        modify(app, account, uid, &add_ids, &remove_ids).await?;
    }
    let msg = get(app, account, &format!("/messages/{}?format=minimal", enc(uid))).await?;
    Ok(msg["labelIds"].as_array().into_iter().flatten().filter_map(|l| names.get(l.as_str()?).cloned()).collect())
}

/// Moving changes labels; the id stays the same.
pub async fn move_message(app: &AppHandle, account: &Value, folder: &str, uid: &Value, target: &str) -> ApiResult<Value> {
    let id = uid.as_str().unwrap_or_default();
    if target == "TRASH" {
        req(app, account, Method::POST, &format!("/messages/{}/trash", enc(id)), None).await?;
        return Ok(uid.clone());
    }
    if folder == "TRASH" {
        req(app, account, Method::POST, &format!("/messages/{}/untrash", enc(id)), None).await?;
    }
    let removable: Vec<String> =
        if !folder.is_empty() && !["TRASH", "STARRED", "SENT", "DRAFT"].contains(&folder) { vec![folder.to_string()] } else { Vec::new() };
    modify(app, account, id, &[target.to_string()], &removable).await?;
    Ok(uid.clone())
}

pub async fn expunge(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<()> {
    req(app, account, Method::DELETE, &format!("/messages/{}", enc(uid.as_str().unwrap_or_default())), None).await.map(|_| ())
}

pub async fn append(app: &AppHandle, account: &Value, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let data = B64URL.encode(raw);
    if folder == "DRAFT" {
        let draft = req(app, account, Method::POST, "/drafts", Some(json!({ "message": { "raw": data } }))).await?;
        return Ok(draft["message"]["id"].clone());
    }
    let mut labels = vec![folder.to_string()];
    if !crate::json::truthy(&flags["seen"]) {
        labels.push("UNREAD".into());
    }
    let msg = req(app, account, Method::POST, "/messages?internalDateSource=dateHeader", Some(json!({ "raw": data, "labelIds": labels }))).await?;
    Ok(msg["id"].clone())
}

pub async fn find_by_message_id(app: &AppHandle, account: &Value, folder: &str, message_id: &str) -> ApiResult<Value> {
    let q = enc(&format!("rfc822msgid:{}", message_id.replace(['<', '>'], "")));
    let res = get(app, account, &format!("/messages?q={q}&labelIds={}&includeSpamTrash=true", enc(folder))).await?;
    Ok(res["messages"][0]["id"].clone())
}

async fn label_name(app: &AppHandle, account: &Value, id: &str) -> ApiResult<String> {
    Ok(get(app, account, &format!("/labels/{}", enc(id))).await?["name"].as_str().unwrap_or_default().to_string())
}

pub async fn create_folder(app: &AppHandle, account: &Value, parent: &str, name: &str) -> ApiResult<String> {
    let full = if parent.is_empty() { name.to_string() } else { format!("{}/{name}", label_name(app, account, parent).await?) };
    let label =
        req(app, account, Method::POST, "/labels", Some(json!({ "name": full, "labelListVisibility": "labelShow", "messageListVisibility": "show" })))
            .await?;
    Ok(label["id"].as_str().unwrap_or_default().to_string())
}

pub async fn rename_folder(app: &AppHandle, account: &Value, folder: &str, name: &str) -> ApiResult<String> {
    let current = label_name(app, account, folder).await?;
    let full = match current.rfind('/') {
        Some(i) => format!("{}/{name}", &current[..i]),
        None => name.to_string(),
    };
    req(app, account, Method::PATCH, &format!("/labels/{}", enc(folder)), Some(json!({ "name": full }))).await?;
    Ok(folder.to_string())
}

pub async fn delete_folder(app: &AppHandle, account: &Value, folder: &str) -> ApiResult<()> {
    req(app, account, Method::DELETE, &format!("/labels/{}", enc(folder)), None).await.map(|_| ())
}

/// Send a finished MIME message (Gmail files it in "Sent" itself).
pub async fn send(app: &AppHandle, account: &Value, raw: &[u8]) -> ApiResult<()> {
    req(app, account, Method::POST, "/messages/send", Some(json!({ "raw": B64URL.encode(raw) }))).await.map(|_| ())
}

pub async fn purge_older(app: &AppHandle, account: &Value, folder: &str, days: i64) -> ApiResult<usize> {
    let q = if days > 0 { format!("&q={}", enc(&format!("older_than:{}d", days.max(1)))) } else { String::new() };
    let spam_trash = if folder == "TRASH" || folder == "SPAM" { "&includeSpamTrash=true" } else { "" };
    let mut count = 0;
    for _ in 0..1000 {
        let res = get(app, account, &format!("/messages?maxResults=500&labelIds={}{q}{spam_trash}", enc(folder))).await?;
        let ids: Vec<Value> = res["messages"].as_array().into_iter().flatten().map(|m| m["id"].clone()).collect();
        if ids.is_empty() {
            break;
        }
        count += ids.len();
        req(app, account, Method::POST, "/messages/batchDelete", Some(json!({ "ids": ids }))).await?;
    }
    Ok(count)
}

pub async fn test(app: &AppHandle, account: &Value) -> ApiResult<()> {
    get(app, account, "/profile").await.map(|_| ())
}

pub fn close(account_id: &str) {
    PAGE_TOKENS.lock().retain(|k, _| !k.starts_with(&format!("{account_id}|")));
    LABELS.lock().remove(account_id);
}

/// A cheap check for news (history since the last check).
pub async fn changes(app: &AppHandle, account: &Value, cursor: Option<&str>) -> ApiResult<(String, bool)> {
    if let Some(c) = cursor {
        match get(app, account, &format!("/history?startHistoryId={}&maxResults=50", enc(c))).await {
            Ok(res) => {
                let next = res["historyId"].as_str().map(str::to_string).unwrap_or_else(|| c.to_string());
                return Ok((next, res["history"].as_array().is_some_and(|h| !h.is_empty())));
            }
            Err(e) if e.code == "NOT_FOUND" => {}
            Err(e) => return Err(e),
        }
    }
    let profile = get(app, account, "/profile").await?;
    let id = profile["historyId"].as_str().map(str::to_string).unwrap_or_else(|| profile["historyId"].to_string());
    Ok((id, cursor.is_some()))
}
