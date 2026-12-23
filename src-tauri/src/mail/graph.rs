//! Microsoft accounts through the Microsoft Graph API (Outlook.com,
//! Microsoft 365). Folder paths and message uids are Graph ids; messages
//! are read and sent as MIME (`$value`, sendMail with base64 MIME).

use super::http::{Api, Body, call, enc};
use super::search;
use crate::error::ApiResult;
use parking_lot::Mutex;
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use tauri::AppHandle;

const BASE: &str = "https://graph.microsoft.com/v1.0/me";
/// Largest page Graph serves.
const MAX_TOP: u64 = 1000;
/// Trash folder of the API (when the folder list names none).
pub const TRASH: &str = "deleteditems";
const SELECT: &str =
    "id,subject,from,toRecipients,receivedDateTime,isRead,flag,internetMessageId,conversationId,hasAttachments,importance,categories";
const WELL_KNOWN: [(&str, &str); 6] = [
    ("inbox", "inbox"),
    ("sentitems", "sent"),
    ("drafts", "drafts"),
    ("deleteditems", "trash"),
    ("junkemail", "junk"),
    ("archive", "archive"),
];

fn url(path: &str) -> String {
    if path.starts_with("http") { path.to_string() } else { format!("{BASE}{path}") }
}

async fn get(app: &AppHandle, account: &Value, path: &str) -> ApiResult<Value> {
    Ok(call(app, account, Api::Graph, Method::GET, &url(path), Body::None).await?.json())
}

async fn send_json(app: &AppHandle, account: &Value, method: Method, path: &str, body: Value) -> ApiResult<Value> {
    Ok(call(app, account, Api::Graph, method, &url(path), Body::Json(body)).await?.json())
}

/// MIME as Graph wants it: base64 text.
fn mime_body(raw: &[u8]) -> Body {
    use base64::Engine;
    Body::Bytes("text/plain", base64::engine::general_purpose::STANDARD.encode(raw).into_bytes())
}

/// All pages of a list.
async fn all(app: &AppHandle, account: &Value, path: &str) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut next = Some(url(path));
    while let Some(u) = next {
        let page = get(app, account, &u).await?;
        out.extend(page["value"].as_array().cloned().unwrap_or_default());
        next = page["@odata.nextLink"].as_str().map(str::to_string);
    }
    Ok(out)
}

/// Ids of the well-known folders → role (asked once per account).
static ROLES: LazyLock<Mutex<HashMap<String, HashMap<String, String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

async fn roles(app: &AppHandle, account: &Value) -> HashMap<String, String> {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    if let Some(m) = ROLES.lock().get(&id) {
        return m.clone();
    }
    let mut map = HashMap::new();
    for (name, role) in WELL_KNOWN {
        if let Ok(f) = get(app, account, &format!("/mailFolders/{name}?$select=id")).await {
            if let Some(fid) = f["id"].as_str() {
                map.insert(fid.to_string(), role.to_string());
            }
        }
    }
    ROLES.lock().insert(id, map.clone());
    map
}

pub async fn list_folders(app: &AppHandle, account: &Value) -> ApiResult<Vec<Value>> {
    let role_map = roles(app, account).await;
    let mut result = Vec::new();
    let mut stack = vec![("/mailFolders?$top=100".to_string(), 0usize)];
    // Depth-first, keeping the order of the server (children after parents).
    let mut ordered: Vec<(usize, Vec<Value>)> = Vec::new();
    while let Some((path, depth)) = stack.pop() {
        ordered.push((depth, all(app, account, &path).await?));
        let (_, list) = ordered.last().expect("pushed");
        for f in list.iter().rev() {
            if f["childFolderCount"].as_u64().unwrap_or(0) > 0 {
                stack.push((format!("/mailFolders/{}/childFolders?$top=100", enc(f["id"].as_str().unwrap_or_default())), depth + 1));
            }
        }
    }
    // Rebuild the tree order: parent, then its children.
    let mut children: HashMap<String, Vec<Value>> = HashMap::new();
    let mut top = Vec::new();
    for (depth, list) in ordered {
        for f in list {
            if depth == 0 {
                top.push(f);
            } else {
                children.entry(f["parentFolderId"].as_str().unwrap_or_default().to_string()).or_default().push(f);
            }
        }
    }
    fn walk(f: &Value, depth: usize, children: &HashMap<String, Vec<Value>>, roles: &HashMap<String, String>, out: &mut Vec<Value>) {
        let id = f["id"].as_str().unwrap_or_default();
        out.push(json!({
            "path": id, "name": f["displayName"], "role": roles.get(id).map(String::as_str).unwrap_or("folder"),
            "unseen": f["unreadItemCount"].as_u64().unwrap_or(0), "depth": depth
        }));
        for c in children.get(id).into_iter().flatten() {
            walk(c, depth + 1, children, roles, out);
        }
    }
    for f in &top {
        walk(f, 0, &children, &role_map, &mut result);
    }
    Ok(result)
}

fn addr(a: &Value) -> Value {
    json!({ "name": a["emailAddress"]["name"].as_str().unwrap_or_default(), "address": a["emailAddress"]["address"].as_str().unwrap_or_default() })
}

fn summary(m: &Value) -> Value {
    let importance = m["importance"].as_str().unwrap_or_default();
    json!({
        "uid": m["id"],
        "subject": m["subject"].as_str().unwrap_or_default(),
        "from": addr(&m["from"]),
        "to": m["toRecipients"].as_array().into_iter().flatten().map(addr).collect::<Vec<_>>(),
        "date": m["receivedDateTime"].as_str().map(str::to_string).unwrap_or_else(super::mime::now_iso),
        "seen": m["isRead"].as_bool().unwrap_or(false),
        "flagged": m["flag"]["flagStatus"] == "flagged",
        "answered": false,
        "size": 0,
        "hasAttachments": m["hasAttachments"].as_bool().unwrap_or(false),
        "priority": if importance == "high" || importance == "low" { importance } else { "" },
        "messageId": m["internetMessageId"].as_str().unwrap_or_default().trim_start_matches('<').trim_end_matches('>'),
        "inReplyTo": "",
        "threadId": m["conversationId"].as_str().unwrap_or_default(),
        "tags": m["categories"].clone(),
    })
}

pub async fn list_messages(app: &AppHandle, account: &Value, folder: &str, page: u64, query: &str, page_size: Option<u64>) -> ApiResult<Value> {
    let f = enc(folder);
    let plan = (!query.is_empty()).then(|| search::parse(query).to_graph());
    let keep = |list: Vec<Value>| -> Vec<Value> {
        match plan.as_ref().and_then(|p| p.2.as_ref()) {
            Some(post) => list.into_iter().filter(|m| post.matches(m, None)).collect(),
            None => list,
        }
    };
    if let Some((Some(text), _, _)) = &plan {
        // $search gives at most one page and no order.
        if page > 0 {
            return Ok(json!({ "total": 0, "messages": [] }));
        }
        let q = enc(&format!("\"{text}\""));
        let res = get(app, account, &format!("/mailFolders/{f}/messages?$search={q}&$top=100&$select={SELECT}")).await?;
        let mut messages = keep(res["value"].as_array().into_iter().flatten().map(summary).collect());
        messages.sort_by(|a, b| b["date"].as_str().cmp(&a["date"].as_str()));
        return Ok(json!({ "total": messages.len(), "messages": messages }));
    }
    let filter = plan.as_ref().and_then(|p| p.1.clone());
    let order = match &filter {
        Some(flt) => format!("$filter={}&$orderby=receivedDateTime%20desc&$count=true&$select={SELECT}", enc(flt)),
        None => format!("$orderby=receivedDateTime%20desc&$select={SELECT}"),
    };
    let Some(size) = page_size else {
        if page > 0 {
            return Ok(json!({ "total": 0, "messages": [] }));
        }
        let list = keep(all(app, account, &format!("/mailFolders/{f}/messages?$top={MAX_TOP}&{order}")).await?.iter().map(summary).collect());
        return Ok(json!({ "total": list.len(), "messages": list }));
    };
    let res = get(app, account, &format!("/mailFolders/{f}/messages?$top={size}&$skip={}&{order}", page * size)).await?;
    let messages = keep(res["value"].as_array().into_iter().flatten().map(summary).collect());
    let total = if filter.is_some() {
        match (res["@odata.count"].as_u64(), plan.as_ref().and_then(|p| p.2.as_ref())) {
            (Some(n), None) => n,
            _ => page * size + messages.len() as u64 + if res["@odata.nextLink"].is_string() { size } else { 0 },
        }
    } else {
        get(app, account, &format!("/mailFolders/{f}?$select=totalItemCount")).await?["totalItemCount"].as_u64().unwrap_or(0)
    };
    Ok(json!({ "total": total, "messages": messages }))
}

pub async fn raw_message(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<Vec<u8>> {
    let id = enc(uid.as_str().unwrap_or_default());
    Ok(call(app, account, Api::Graph, Method::GET, &url(&format!("/messages/{id}/$value")), Body::None).await?.bytes)
}

pub async fn set_flags(app: &AppHandle, account: &Value, uid: &Value, flags: &Value) -> ApiResult<()> {
    let mut patch = serde_json::Map::new();
    if !flags["seen"].is_null() {
        patch.insert("isRead".into(), json!(crate::json::truthy(&flags["seen"])));
    }
    if !flags["flagged"].is_null() {
        patch.insert("flag".into(), json!({ "flagStatus": if crate::json::truthy(&flags["flagged"]) { "flagged" } else { "notFlagged" } }));
    }
    if !patch.is_empty() {
        send_json(app, account, Method::PATCH, &format!("/messages/{}", enc(uid.as_str().unwrap_or_default())), Value::Object(patch)).await?;
    }
    Ok(())
}

/// Tags are Outlook categories (by name).
pub async fn set_tags(app: &AppHandle, account: &Value, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
    let id = enc(uid.as_str().unwrap_or_default());
    let cur = get(app, account, &format!("/messages/{id}?$select=categories")).await?;
    let drop: Vec<String> = remove.iter().filter_map(|t| t["name"].as_str()).map(str::to_lowercase).collect();
    let mut list: Vec<String> = cur["categories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_str().map(str::to_string))
        .filter(|c| !drop.contains(&c.to_lowercase()))
        .collect();
    for t in add {
        if let Some(n) = t["name"].as_str().filter(|n| !n.is_empty()) {
            if !list.iter().any(|c| c.eq_ignore_ascii_case(n)) {
                list.push(n.to_string());
            }
        }
    }
    send_json(app, account, Method::PATCH, &format!("/messages/{id}"), json!({ "categories": list })).await?;
    Ok(list)
}

pub async fn move_message(app: &AppHandle, account: &Value, uid: &Value, target: &str) -> ApiResult<Value> {
    let moved = send_json(
        app,
        account,
        Method::POST,
        &format!("/messages/{}/move", enc(uid.as_str().unwrap_or_default())),
        json!({ "destinationId": target }),
    )
    .await?;
    Ok(moved["id"].clone())
}

pub async fn expunge(app: &AppHandle, account: &Value, uid: &Value) -> ApiResult<()> {
    call(app, account, Api::Graph, Method::DELETE, &url(&format!("/messages/{}", enc(uid.as_str().unwrap_or_default()))), Body::None).await?;
    Ok(())
}

/// Store a message: Graph creates it as a draft, then it is moved.
pub async fn append(app: &AppHandle, account: &Value, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let created = call(app, account, Api::Graph, Method::POST, &url("/messages"), mime_body(raw)).await?.json();
    let mut id = created["id"].clone();
    if roles(app, account).await.get(folder).map(String::as_str) != Some("drafts") {
        id = move_message(app, account, &id, folder).await?;
    }
    if flags["seen"] == json!(false) {
        set_flags(app, account, &id, &json!({ "seen": false })).await?;
    }
    Ok(id)
}

pub async fn find_by_message_id(app: &AppHandle, account: &Value, folder: &str, message_id: &str) -> ApiResult<Value> {
    let mid = format!("<{}>", message_id.trim().trim_start_matches('<').trim_end_matches('>'));
    let filter = enc(&format!("internetMessageId eq '{}'", mid.replace('\'', "''")));
    let res = get(app, account, &format!("/mailFolders/{}/messages?$filter={filter}&$select=id", enc(folder))).await?;
    Ok(res["value"][0]["id"].clone())
}

pub async fn create_folder(app: &AppHandle, account: &Value, parent: &str, name: &str) -> ApiResult<String> {
    let path = if parent.is_empty() { "/mailFolders".to_string() } else { format!("/mailFolders/{}/childFolders", enc(parent)) };
    let f = send_json(app, account, Method::POST, &path, json!({ "displayName": name })).await?;
    Ok(f["id"].as_str().unwrap_or_default().to_string())
}

pub async fn rename_folder(app: &AppHandle, account: &Value, folder: &str, name: &str) -> ApiResult<String> {
    send_json(app, account, Method::PATCH, &format!("/mailFolders/{}", enc(folder)), json!({ "displayName": name })).await?;
    Ok(folder.to_string())
}

pub async fn delete_folder(app: &AppHandle, account: &Value, folder: &str) -> ApiResult<()> {
    call(app, account, Api::Graph, Method::DELETE, &url(&format!("/mailFolders/{}", enc(folder))), Body::None).await?;
    Ok(())
}

/// Send a finished MIME message (Graph files it in "Sent Items").
pub async fn send(app: &AppHandle, account: &Value, raw: &[u8]) -> ApiResult<()> {
    call(app, account, Api::Graph, Method::POST, &url("/sendMail"), mime_body(raw)).await?;
    Ok(())
}

pub async fn purge_older(app: &AppHandle, account: &Value, folder: &str, days: i64) -> ApiResult<usize> {
    let filter = if days > 0 {
        let before = super::mime::iso_from_ms(crate::json::now_ms() - days * 86_400_000);
        format!("$filter={}&", enc(&format!("receivedDateTime lt {before}")))
    } else {
        String::new()
    };
    let path = format!("/mailFolders/{}/messages?{filter}$select=id&$top=100", enc(folder));
    let mut count = 0;
    for _ in 0..1000 {
        let res = get(app, account, &path).await?;
        let list = res["value"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            break;
        }
        for m in list {
            let id = enc(m["id"].as_str().unwrap_or_default());
            if call(app, account, Api::Graph, Method::POST, &url(&format!("/messages/{id}/permanentDelete")), Body::None).await.is_err() {
                call(app, account, Api::Graph, Method::DELETE, &url(&format!("/messages/{id}")), Body::None).await?;
            }
            count += 1;
        }
    }
    Ok(count)
}

pub async fn test(app: &AppHandle, account: &Value) -> ApiResult<()> {
    close(account["id"].as_str().unwrap_or_default());
    get(app, account, "/mailFolders/inbox?$select=id").await.map(|_| ())
}

pub fn close(account_id: &str) {
    ROLES.lock().remove(account_id);
}

/// A cheap check for news in the inbox (for the background watcher).
pub async fn changes(app: &AppHandle, account: &Value, cursor: Option<&str>) -> ApiResult<(String, bool)> {
    let bx = get(app, account, "/mailFolders/inbox?$select=totalItemCount,unreadItemCount").await?;
    let latest = get(app, account, "/mailFolders/inbox/messages?$top=1&$select=id&$orderby=receivedDateTime%20desc").await?;
    let fp = format!("{}|{}|{}", bx["totalItemCount"], bx["unreadItemCount"], latest["value"][0]["id"].as_str().unwrap_or_default());
    let changed = cursor.is_some_and(|c| c != fp);
    Ok((fp, changed))
}
