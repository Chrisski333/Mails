//! JMAP accounts (RFC 8620/8621; Fastmail and other JMAP servers).
//!
//! Sign-in with an API token (Bearer) or user name and password (Basic).
//! Folder paths are mailbox ids, message uids are email ids (both stable).
//! Also here: Fastmail's masked e-mail addresses and the out-of-office
//! reply (VacationResponse).

use super::mime;
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

const CORE: &str = "urn:ietf:params:jmap:core";
const MAIL: &str = "urn:ietf:params:jmap:mail";
const SUBMISSION: &str = "urn:ietf:params:jmap:submission";
const QUOTA: &str = "urn:ietf:params:jmap:quota";
const VACATION: &str = "urn:ietf:params:jmap:vacationresponse";
const MASKED: &str = "https://www.fastmail.com/dev/maskedemail";
/// Ids per Email/get (servers limit maxObjectsInGet).
const CHUNK: u64 = 500;
/// Keywords that are no tags.
const SYSTEM_KEYWORDS: [&str; 23] = [
    "$seen", "$flagged", "$answered", "$draft", "$forwarded", "$junk", "$notjunk", "$phishing", "$mdnsent", "$recent",
    "$deleted", "$important", "$muted", "$followed", "$memo", "$hasmemo", "$hasattachment", "$hasnoattachment",
    "$autosent", "$unsubscribed", "$canunsubscribe", "$imported", "$istrusted",
];
const LIST_PROPERTIES: [&str; 14] = [
    "id", "threadId", "keywords", "size", "receivedAt", "messageId", "inReplyTo", "from", "to", "subject", "hasAttachment",
    "header:X-Priority:asText", "header:Importance:asText", "header:Priority:asText",
];

/// What the session resource told us.
#[derive(Clone)]
struct Session {
    api_url: String,
    download_url: String,
    upload_url: String,
    account_id: String,
    submission: bool,
    quota: bool,
    masked_account_id: String,
    max_objects: u64,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The session URL: a full URL, or host (+ port) with /.well-known/jmap.
pub fn session_url(account: &Value) -> String {
    let inc = &account["incoming"];
    let host = inc["host"].as_str().unwrap_or_default().trim();
    if host.starts_with("http://") || host.starts_with("https://") {
        return host.to_string();
    }
    let secure = inc["secure"] != json!(false);
    let port = crate::json::num(&inc["port"]).unwrap_or(0.0) as u16;
    let standard = if secure { 443 } else { 80 };
    format!(
        "{}://{host}{}/.well-known/jmap",
        if secure { "https" } else { "http" },
        if port != 0 && port != standard { format!(":{port}") } else { String::new() }
    )
}

fn auth_header(account: &Value) -> String {
    let secret = account["secret"].as_str().unwrap_or_default();
    if account["authType"] == "token" {
        format!("Bearer {secret}")
    } else {
        let user = account["username"].as_str().filter(|u| !u.is_empty()).or_else(|| account["email"].as_str()).unwrap_or_default();
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{secret}")))
    }
}

fn failure(status: u16, detail: &str) -> ApiError {
    let text = format!("JMAP: {detail} ({status})");
    match status {
        401 | 403 => ApiError::new(text, "AUTH_FAILED").var("detail", format!("{status}")),
        404 => ApiError::new(text, "NOT_FOUND"),
        _ => ApiError::new(text, "JMAP").var("detail", detail),
    }
}

fn net_error(e: reqwest::Error) -> ApiError {
    if e.is_timeout() {
        return ApiError::new("The server did not answer in time.", "ETIMEDOUT");
    }
    let detail = e.to_string();
    if detail.contains("dns") || detail.contains("resolve") {
        return ApiError::new(format!("Server not found: {detail}"), "SERVER_NOT_FOUND").var("host", "");
    }
    ApiError::new(format!("Cannot connect to the server ({detail})."), "CONNECT").var("detail", detail)
}

async fn http(account: &Value, req: reqwest::RequestBuilder) -> ApiResult<(u16, String, Vec<u8>)> {
    let res = req
        .header("Authorization", auth_header(account))
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(net_error)?;
    let status = res.status().as_u16();
    let url = res.url().to_string();
    let body = res.bytes().await.map_err(net_error)?.to_vec();
    Ok((status, url, body))
}

async fn session(account: &Value) -> ApiResult<Session> {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    if let Some(s) = SESSIONS.lock().get(&id) {
        return Ok(s.clone());
    }
    let url = session_url(account);
    let (status, final_url, body) = http(account, crate::net::long_client().get(&url).header("Accept", "application/json")).await?;
    if !(200..300).contains(&status) {
        return Err(failure(status, "the session resource was not available"));
    }
    let data: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if data["apiUrl"].as_str().is_none() || data["capabilities"][MAIL].is_null() {
        return Err(ApiError::new("JMAP: the server does not offer JMAP mail", "JMAP"));
    }
    let account_id = data["primaryAccounts"][MAIL]
        .as_str()
        .map(str::to_string)
        .or_else(|| data["accounts"].as_object().and_then(|m| m.keys().next().cloned()))
        .ok_or_else(|| ApiError::new("JMAP: no mail account in the JMAP session", "JMAP"))?;
    let base = url::Url::parse(&final_url).ok();
    let abs = |u: &Value| -> String {
        let s = u.as_str().unwrap_or_default();
        let joined = base.as_ref().and_then(|b| b.join(s).ok()).map(|u| u.to_string()).unwrap_or_else(|| s.to_string());
        joined.replace("%7B", "{").replace("%7D", "}").replace("%7b", "{").replace("%7d", "}")
    };
    let acc_caps = &data["accounts"][&account_id]["accountCapabilities"];
    let masked = if data["capabilities"][MASKED].is_null() {
        String::new()
    } else {
        data["primaryAccounts"][MASKED]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| if acc_caps[MASKED].is_null() { String::new() } else { account_id.clone() })
    };
    let s = Session {
        api_url: abs(&data["apiUrl"]),
        download_url: abs(&data["downloadUrl"]),
        upload_url: abs(&data["uploadUrl"]),
        submission: !data["capabilities"][SUBMISSION].is_null() && !acc_caps[SUBMISSION].is_null(),
        quota: !data["capabilities"][QUOTA].is_null(),
        masked_account_id: masked,
        max_objects: data["capabilities"][CORE]["maxObjectsInGet"].as_u64().unwrap_or(CHUNK).clamp(1, CHUNK),
        account_id,
    };
    SESSIONS.lock().insert(id, s.clone());
    Ok(s)
}

/// Responses of a request, by call id.
type Responses = HashMap<String, Value>;

/// Run method calls; the account id is added to every call.
async fn api(account: &Value, calls: Vec<(&str, Value, &str)>, using: &[&str]) -> ApiResult<Responses> {
    for attempt in 0..2 {
        let s = session(account).await?;
        let method_calls: Vec<Value> = calls
            .iter()
            .map(|(name, args, id)| {
                let mut a = args.clone();
                if a.get("accountId").is_none() {
                    a["accountId"] = json!(s.account_id);
                }
                json!([name, a, id])
            })
            .collect();
        let req = crate::net::long_client()
            .post(&s.api_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(serde_json::to_vec(&json!({ "using": using, "methodCalls": method_calls }))?);
        let (status, _, body) = http(account, req).await?;
        if !(200..300).contains(&status) {
            // A stale session (moved API): fetched again once.
            if attempt == 0 && status != 401 && status != 403 {
                SESSIONS.lock().remove(account["id"].as_str().unwrap_or_default());
                continue;
            }
            let info: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let detail = info["detail"].as_str().or_else(|| info["title"].as_str()).or_else(|| info["type"].as_str()).unwrap_or("request failed");
            return Err(failure(status, detail));
        }
        let data: Value = serde_json::from_slice(&body)?;
        let mut out: Responses = HashMap::new();
        for r in data["methodResponses"].as_array().into_iter().flatten() {
            let (name, args, id) = (r[0].as_str().unwrap_or_default(), &r[1], r[2].as_str().unwrap_or_default());
            if name == "error" {
                let t = args["type"].as_str().unwrap_or_default();
                let code = if t == "notFound" || t == "stateMismatch" { "NOT_FOUND" } else { "JMAP" };
                return Err(ApiError::new(format!("JMAP: {}", args["description"].as_str().unwrap_or(t)), code));
            }
            let entry = out.entry(id.to_string()).or_insert_with(|| json!({}));
            if let (Some(e), Some(a)) = (entry.as_object_mut(), args.as_object()) {
                for (k, v) in a {
                    e.insert(k.clone(), v.clone());
                }
            }
        }
        return Ok(out);
    }
    Err(ApiError::new("JMAP: request failed", "JMAP"))
}

/// Fail on notCreated / notUpdated / notDestroyed.
fn check_set(result: &Value, what: &str) -> ApiResult<Value> {
    for k in ["notCreated", "notUpdated", "notDestroyed"] {
        if let Some((_, p)) = result[k].as_object().and_then(|m| m.iter().next()) {
            let t = p["type"].as_str().unwrap_or("error");
            let code = if t == "notFound" { "NOT_FOUND" } else { "JMAP" };
            return Err(ApiError::new(format!("JMAP: {what} failed ({})", p["description"].as_str().unwrap_or(t)), code));
        }
    }
    Ok(result.clone())
}

fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut s = template.to_string();
    for (k, v) in values {
        s = s.replace(&format!("{{{k}}}"), &super::http::enc(v));
    }
    s
}

async fn upload(account: &Value, raw: &[u8], ctype: &str) -> ApiResult<String> {
    let s = session(account).await?;
    let url = fill(&s.upload_url, &[("accountId", &s.account_id)]);
    let (status, _, body) = http(account, crate::net::long_client().post(url).header("Content-Type", ctype).body(raw.to_vec())).await?;
    if !(200..300).contains(&status) {
        return Err(failure(status, "upload failed"));
    }
    let v: Value = serde_json::from_slice(&body)?;
    Ok(v["blobId"].as_str().unwrap_or_default().to_string())
}

/* ---- folders ---- */

async fn mailboxes(account: &Value) -> ApiResult<Vec<Value>> {
    let r = api(
        account,
        vec![("Mailbox/get", json!({ "ids": null, "properties": ["id", "name", "parentId", "role", "sortOrder", "unreadEmails", "totalEmails"] }), "m")],
        &[CORE, MAIL],
    )
    .await?;
    Ok(r["m"]["list"].as_array().cloned().unwrap_or_default())
}

fn role(r: &Value) -> &'static str {
    match r.as_str().unwrap_or_default() {
        "inbox" => "inbox",
        "sent" => "sent",
        "drafts" => "drafts",
        "trash" => "trash",
        "junk" => "junk",
        "archive" => "archive",
        _ => "folder",
    }
}

pub async fn list_folders(account: &Value) -> ApiResult<Vec<Value>> {
    let list = mailboxes(account).await?;
    let mut children: HashMap<String, Vec<&Value>> = HashMap::new();
    for m in &list {
        children.entry(m["parentId"].as_str().unwrap_or_default().to_string()).or_default().push(m);
    }
    for v in children.values_mut() {
        v.sort_by(|a, b| {
            a["sortOrder"].as_i64().unwrap_or(0).cmp(&b["sortOrder"].as_i64().unwrap_or(0)).then_with(|| {
                a["name"].as_str().unwrap_or_default().to_lowercase().cmp(&b["name"].as_str().unwrap_or_default().to_lowercase())
            })
        });
    }
    let entry = |m: &Value, depth: usize| json!({ "path": m["id"], "name": m["name"], "role": role(&m["role"]), "unseen": m["unreadEmails"].as_u64().unwrap_or(0), "depth": depth });
    let mut out = Vec::new();
    fn walk(parent: &str, depth: usize, children: &HashMap<String, Vec<&Value>>, out: &mut Vec<Value>, entry: &dyn Fn(&Value, usize) -> Value) {
        for m in children.get(parent).into_iter().flatten() {
            out.push(entry(m, depth));
            walk(m["id"].as_str().unwrap_or_default(), depth + 1, children, out, entry);
        }
    }
    walk("", 0, &children, &mut out, &entry);
    // Mailboxes whose parent is missing.
    let seen: std::collections::HashSet<String> = out.iter().filter_map(|f| f["path"].as_str().map(str::to_string)).collect();
    for m in &list {
        if !seen.contains(m["id"].as_str().unwrap_or_default()) {
            out.push(entry(m, 0));
        }
    }
    Ok(out)
}

async fn mailbox_by_role(account: &Value, r: &str) -> ApiResult<Option<String>> {
    Ok(mailboxes(account).await?.iter().find(|m| m["role"] == r).and_then(|m| m["id"].as_str().map(str::to_string)))
}

pub async fn create_folder(account: &Value, parent: &str, name: &str) -> ApiResult<String> {
    let parent = if parent.is_empty() { Value::Null } else { json!(parent) };
    let r = api(account, vec![("Mailbox/set", json!({ "create": { "f": { "name": name, "parentId": parent } } }), "s")], &[CORE, MAIL]).await?;
    let s = check_set(&r["s"], "creating the folder")?;
    Ok(s["created"]["f"]["id"].as_str().unwrap_or_default().to_string())
}

pub async fn rename_folder(account: &Value, folder: &str, name: &str) -> ApiResult<String> {
    let r = api(account, vec![("Mailbox/set", json!({ "update": { folder: { "name": name } } }), "s")], &[CORE, MAIL]).await?;
    check_set(&r["s"], "renaming the folder")?;
    Ok(folder.to_string())
}

/// Delete a mailbox, its children first.
pub async fn delete_folder(account: &Value, folder: &str) -> ApiResult<()> {
    let list = mailboxes(account).await?;
    fn walk(id: &str, list: &[Value], order: &mut Vec<String>) {
        for m in list.iter().filter(|m| m["parentId"] == id) {
            walk(m["id"].as_str().unwrap_or_default(), list, order);
        }
        order.push(id.to_string());
    }
    let mut order = Vec::new();
    walk(folder, &list, &mut order);
    let r = api(account, vec![("Mailbox/set", json!({ "destroy": order, "onDestroyRemoveEmails": true }), "s")], &[CORE, MAIL]).await?;
    check_set(&r["s"], "deleting the folder").map(|_| ())
}

/* ---- messages ---- */

fn bracketless(ids: &Value) -> String {
    ids[0].as_str().unwrap_or_default().trim_start_matches('<').trim_end_matches('>').to_string()
}

fn addr(a: &Value) -> Value {
    json!({ "name": a["name"].as_str().unwrap_or_default(), "address": a["email"].as_str().unwrap_or_default() })
}

fn tags(kw: &Value) -> Vec<String> {
    kw.as_object()
        .into_iter()
        .flatten()
        .filter(|(k, v)| crate::json::truthy(v) && !SYSTEM_KEYWORDS.contains(&k.to_lowercase().as_str()))
        .map(|(k, _)| k.clone())
        .collect()
}

pub fn summary(e: &Value) -> Value {
    let kw = &e["keywords"];
    let h = |n: &str| e[format!("header:{n}:asText")].as_str().map(str::to_string);
    json!({
        "uid": e["id"],
        "subject": e["subject"].as_str().unwrap_or_default(),
        "from": e["from"].get(0).map(addr).unwrap_or_else(|| json!({ "name": "", "address": "" })),
        "to": e["to"].as_array().into_iter().flatten().map(addr).collect::<Vec<_>>(),
        "date": e["receivedAt"].as_str().map(str::to_string).unwrap_or_else(mime::now_iso),
        "seen": crate::json::truthy(&kw["$seen"]),
        "flagged": crate::json::truthy(&kw["$flagged"]),
        "answered": crate::json::truthy(&kw["$answered"]),
        "size": e["size"].as_u64().unwrap_or(0),
        "hasAttachments": e["hasAttachment"].as_bool().unwrap_or(false),
        "priority": mime::priority_of(|n| match n {
            "x-priority" => h("X-Priority"),
            "importance" => h("Importance"),
            "priority" => h("Priority"),
            _ => None,
        }),
        "messageId": bracketless(&e["messageId"]),
        "inReplyTo": bracketless(&e["inReplyTo"]),
        "threadId": e["threadId"].as_str().unwrap_or_default(),
        "tags": tags(kw),
    })
}

async fn summaries(account: &Value, ids: &[Value], max: u64) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    for chunk in ids.chunks(max as usize) {
        let r = api(account, vec![("Email/get", json!({ "ids": chunk, "properties": LIST_PROPERTIES }), "g")], &[CORE, MAIL]).await?;
        let by_id: HashMap<String, &Value> =
            r["g"]["list"].as_array().into_iter().flatten().filter_map(|e| Some((e["id"].as_str()?.to_string(), e))).collect();
        out.extend(chunk.iter().filter_map(|id| by_id.get(id.as_str()?).map(|e| summary(e))));
    }
    Ok(out)
}

pub async fn list_messages(account: &Value, folder: &str, page: u64, query: &str, page_size: Option<u64>) -> ApiResult<Value> {
    let filter = if query.is_empty() { json!({ "inMailbox": folder }) } else { super::search::parse(query).to_jmap(folder) };
    let sort = json!([{ "property": "receivedAt", "isAscending": false }]);
    let s = session(account).await?;
    let Some(size) = page_size else {
        if page > 0 {
            return Ok(json!({ "total": 0, "messages": [] }));
        }
        let mut messages = Vec::new();
        let mut position = 0u64;
        loop {
            let r = api(
                account,
                vec![("Email/query", json!({ "filter": filter, "sort": sort, "position": position, "limit": s.max_objects, "calculateTotal": true }), "q")],
                &[CORE, MAIL],
            )
            .await?;
            let total = r["q"]["total"].as_u64().unwrap_or(0);
            let ids = r["q"]["ids"].as_array().cloned().unwrap_or_default();
            messages.extend(summaries(account, &ids, s.max_objects).await?);
            position += ids.len() as u64;
            if ids.is_empty() || position >= total || position > 1_000_000 {
                break;
            }
        }
        return Ok(json!({ "total": messages.len(), "messages": messages }));
    };
    let r = api(
        account,
        vec![
            ("Email/query", json!({ "filter": filter, "sort": sort, "position": page * size, "limit": size, "calculateTotal": true }), "q"),
            ("Email/get", json!({ "#ids": { "resultOf": "q", "name": "Email/query", "path": "/ids" }, "properties": LIST_PROPERTIES }), "g"),
        ],
        &[CORE, MAIL],
    )
    .await?;
    let ids: Vec<String> = r["q"]["ids"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_string)).collect();
    let by_id: HashMap<String, &Value> =
        r["g"]["list"].as_array().into_iter().flatten().filter_map(|e| Some((e["id"].as_str()?.to_string(), e))).collect();
    let messages: Vec<Value> = ids.iter().filter_map(|id| by_id.get(id).map(|e| summary(e))).collect();
    Ok(json!({ "total": r["q"]["total"].as_u64().unwrap_or(ids.len() as u64), "messages": messages }))
}

pub async fn raw_message(account: &Value, uid: &Value) -> ApiResult<Vec<u8>> {
    let s = session(account).await?;
    let r = api(account, vec![("Email/get", json!({ "ids": [uid], "properties": ["blobId", "mailboxIds"] }), "g")], &[CORE, MAIL]).await?;
    let email = &r["g"]["list"][0];
    let in_mailbox = email["mailboxIds"].as_object().is_some_and(|m| m.values().any(crate::json::truthy));
    let blob = email["blobId"].as_str().unwrap_or_default();
    if blob.is_empty() || !in_mailbox {
        return Err(ApiError::new("JMAP: message not found", "NOT_FOUND"));
    }
    let url = fill(&s.download_url, &[("accountId", &s.account_id), ("blobId", blob), ("name", "message.eml"), ("type", "message/rfc822")]);
    let (status, _, body) = http(account, crate::net::long_client().get(url).header("Accept", "message/rfc822")).await?;
    if !(200..300).contains(&status) {
        return Err(failure(status, "download failed"));
    }
    Ok(body)
}

async fn patch_keywords(account: &Value, uid: &str, changes: &[(String, bool)]) -> ApiResult<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let mut patch = serde_json::Map::new();
    for (k, on) in changes {
        patch.insert(format!("keywords/{k}"), if *on { json!(true) } else { Value::Null });
    }
    let r = api(account, vec![("Email/set", json!({ "update": { uid: patch } }), "s")], &[CORE, MAIL]).await?;
    check_set(&r["s"], "changing the message").map(|_| ())
}

pub async fn set_flags(account: &Value, uid: &Value, flags: &Value) -> ApiResult<()> {
    let mut changes = Vec::new();
    for (k, kw) in [("seen", "$seen"), ("flagged", "$flagged"), ("answered", "$answered")] {
        if !flags[k].is_null() {
            changes.push((kw.to_string(), crate::json::truthy(&flags[k])));
        }
    }
    if !flags["junk"].is_null() {
        let j = crate::json::truthy(&flags["junk"]);
        changes.push(("$junk".into(), j));
        changes.push(("$notjunk".into(), !j));
    }
    patch_keywords(account, uid.as_str().unwrap_or_default(), &changes).await
}

pub async fn set_tags(account: &Value, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
    let id = uid.as_str().unwrap_or_default();
    let mut changes: Vec<(String, bool)> = remove.iter().filter_map(|t| t["keyword"].as_str()).map(|k| (k.to_string(), false)).collect();
    changes.extend(add.iter().filter_map(|t| t["keyword"].as_str()).filter(|k| !k.is_empty()).map(|k| (k.to_string(), true)));
    patch_keywords(account, id, &changes).await?;
    let r = api(account, vec![("Email/get", json!({ "ids": [id], "properties": ["keywords"] }), "g")], &[CORE, MAIL]).await?;
    Ok(tags(&r["g"]["list"][0]["keywords"]))
}

pub async fn move_message(account: &Value, uid: &Value, target: &str) -> ApiResult<Value> {
    let id = uid.as_str().unwrap_or_default();
    let r = api(account, vec![("Email/set", json!({ "update": { id: { "mailboxIds": { target: true } } } }), "s")], &[CORE, MAIL]).await?;
    check_set(&r["s"], "moving the message")?;
    Ok(uid.clone())
}

pub async fn expunge(account: &Value, uid: &Value) -> ApiResult<()> {
    let r = api(account, vec![("Email/set", json!({ "destroy": [uid] }), "s")], &[CORE, MAIL]).await?;
    check_set(&r["s"], "deleting the message").map(|_| ())
}

/// Date header of a source as UTC (receivedAt of imported messages).
fn date_of(raw: &[u8]) -> Option<String> {
    mime::parse_headers(mime::header_block(raw)).date.map(|d| d.replace(".000Z", "Z"))
}

pub async fn append(account: &Value, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let blob = upload(account, raw, "message/rfc822").await?;
    let mut keywords = serde_json::Map::new();
    if flags["seen"] != json!(false) {
        keywords.insert("$seen".into(), json!(true));
    }
    if crate::json::truthy(&flags["draft"]) {
        keywords.insert("$draft".into(), json!(true));
    }
    if crate::json::truthy(&flags["flagged"]) {
        keywords.insert("$flagged".into(), json!(true));
    }
    let mut email = json!({ "blobId": blob, "mailboxIds": { folder: true }, "keywords": keywords });
    if let Some(d) = date_of(raw) {
        email["receivedAt"] = json!(d);
    }
    let r = api(account, vec![("Email/import", json!({ "emails": { "i": email } }), "i")], &[CORE, MAIL]).await?;
    Ok(check_set(&r["i"], "storing the message")?["created"]["i"]["id"].clone())
}

pub async fn find_by_message_id(account: &Value, folder: &str, message_id: &str) -> ApiResult<Value> {
    let id = message_id.trim().trim_start_matches('<').trim_end_matches('>');
    if id.is_empty() {
        return Ok(Value::Null);
    }
    let r = api(
        account,
        vec![("Email/query", json!({ "filter": { "inMailbox": folder, "header": ["Message-ID", id] }, "limit": 1 }), "q")],
        &[CORE, MAIL],
    )
    .await?;
    Ok(r["q"]["ids"][0].clone())
}

/// The sender identity for an address (created when the server allows).
async fn identity_for(account: &Value, from: &str, name: &str) -> ApiResult<Value> {
    let using = [CORE, MAIL, SUBMISSION];
    let r = api(account, vec![("Identity/get", json!({ "ids": null }), "i")], &using).await?;
    let list = r["i"]["list"].as_array().cloned().unwrap_or_default();
    let lower = from.to_lowercase();
    let found = list.iter().find(|x| x["email"].as_str().unwrap_or_default().to_lowercase() == lower).or_else(|| {
        list.iter().find(|x| {
            let e = x["email"].as_str().unwrap_or_default().to_lowercase();
            e.starts_with("*@") && lower.ends_with(&e[1..])
        })
    });
    if let Some(f) = found {
        return Ok(f.clone());
    }
    let created = async {
        let r = api(account, vec![("Identity/set", json!({ "create": { "n": { "name": name, "email": from } } }), "s")], &using).await?;
        Ok::<_, ApiError>(check_set(&r["s"], "creating the sender identity")?["created"]["n"].clone())
    }
    .await;
    match created {
        Ok(c) => Ok(c),
        Err(e) => list.first().cloned().ok_or(e),
    }
}

/// Send a finished message: imported as draft, submitted, then removed;
/// a copy goes to the sent folder.
pub async fn send(account: &Value, from: &super::mime::Addr, rcpt: &[String], wire: &[u8], copy: &[u8], sent_folder: Option<&str>) -> ApiResult<()> {
    let s = session(account).await?;
    if !s.submission {
        return Err(ApiError::new("JMAP: this server does not allow sending (no submission capability).", "NO_SUBMISSION"));
    }
    if rcpt.is_empty() {
        return Err(ApiError::new("The message has no recipients.", "NO_RECIPIENTS"));
    }
    let identity = identity_for(account, &from.address, &from.name).await?;
    let outbox = match mailbox_by_role(account, "drafts").await? {
        Some(d) => d,
        None => match sent_folder {
            Some(f) => f.to_string(),
            None => mailbox_by_role(account, "inbox").await?.unwrap_or_default(),
        },
    };
    let blob = upload(account, wire, "message/rfc822").await?;
    let envelope = json!({ "mailFrom": { "email": from.address }, "rcptTo": rcpt.iter().map(|e| json!({ "email": e })).collect::<Vec<_>>() });
    let r = api(
        account,
        vec![
            ("Email/import", json!({ "emails": { "e": { "blobId": blob, "mailboxIds": { outbox: true }, "keywords": { "$seen": true, "$draft": true } } } }), "i"),
            (
                "EmailSubmission/set",
                json!({ "create": { "s": { "identityId": identity["id"], "emailId": "#e", "envelope": envelope } }, "onSuccessDestroyEmail": ["#s"] }),
                "s",
            ),
        ],
        &[CORE, MAIL, SUBMISSION],
    )
    .await?;
    check_set(&r["i"], "preparing the message")?;
    check_set(&r["s"], "sending")?;
    if let Some(f) = sent_folder {
        let _ = append(account, f, copy, &json!({ "seen": true })).await;
    }
    Ok(())
}

pub async fn purge_older(account: &Value, folder: &str, days: i64) -> ApiResult<usize> {
    let mut filter = json!({ "inMailbox": folder });
    if days > 0 {
        filter["before"] = json!(mime::iso_from_ms(crate::json::now_ms() - days * 86_400_000).replace(".000Z", "Z"));
    }
    let mut count = 0;
    for _ in 0..1000 {
        let r = api(account, vec![("Email/query", json!({ "filter": filter, "limit": CHUNK }), "q")], &[CORE, MAIL]).await?;
        let ids = r["q"]["ids"].as_array().cloned().unwrap_or_default();
        if ids.is_empty() {
            break;
        }
        let d = api(account, vec![("Email/set", json!({ "destroy": ids }), "d")], &[CORE, MAIL]).await?;
        let n = d["d"]["destroyed"].as_array().map_or(0, Vec::len);
        count += n;
        if n == 0 {
            break;
        }
    }
    Ok(count)
}

pub async fn quota(account: &Value) -> ApiResult<Value> {
    let s = session(account).await?;
    if !s.quota {
        return Ok(Value::Null);
    }
    let Ok(r) = api(account, vec![("Quota/get", json!({ "ids": null }), "q")], &[CORE, QUOTA]).await else { return Ok(Value::Null) };
    let q = r["q"]["list"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["resourceType"] == "octets" && (x["scope"] == "account" || x["scope"].is_null()));
    Ok(match q {
        Some(q) if q["hardLimit"].as_u64().unwrap_or(0) > 0 => json!({ "used": q["used"].as_u64().unwrap_or(0), "limit": q["hardLimit"] }),
        _ => Value::Null,
    })
}

pub async fn test(account: &Value) -> ApiResult<()> {
    close(account["id"].as_str().unwrap_or_default());
    mailboxes(account).await.map(|_| ())
}

pub fn close(account_id: &str) {
    SESSIONS.lock().remove(account_id);
}

/// A cheap check for news: the Email state.
pub async fn changes(account: &Value, cursor: Option<&str>) -> ApiResult<(String, bool)> {
    let r = api(account, vec![("Email/get", json!({ "ids": [], "properties": ["id"] }), "g")], &[CORE, MAIL]).await?;
    let state = r["g"]["state"].as_str().unwrap_or_default().to_string();
    let changed = cursor.is_some_and(|c| c != state);
    Ok((state, changed))
}

/* ---- masked e-mail addresses (Fastmail) ---- */

async fn masked_account(account: &Value) -> ApiResult<String> {
    let s = session(account).await?;
    if !s.masked_account_id.is_empty() {
        return Ok(s.masked_account_id);
    }
    close(account["id"].as_str().unwrap_or_default());
    let again = session(account).await?;
    if again.masked_account_id.is_empty() {
        return Err(ApiError::new(
            "This account offers no masked e-mail addresses (Fastmail API token with the \"Masked Email\" permission needed).",
            "MASKED_UNSUPPORTED",
        ));
    }
    Ok(again.masked_account_id)
}

fn masked_of(x: &Value) -> Value {
    let s = |k: &str| x[k].as_str().unwrap_or_default().to_string();
    json!({
        "id": s("id"), "email": s("email"), "state": x["state"].as_str().unwrap_or("enabled"),
        "forDomain": s("forDomain"), "description": s("description"), "createdAt": s("createdAt"), "lastMessageAt": s("lastMessageAt"),
    })
}

pub async fn masked_list(account: &Value) -> ApiResult<Value> {
    let id = masked_account(account).await?;
    let r = api(account, vec![("MaskedEmail/get", json!({ "accountId": id, "ids": null }), "g")], &[CORE, MASKED]).await?;
    let mut list: Vec<Value> = r["g"]["list"].as_array().into_iter().flatten().filter(|x| x["state"] != "deleted").map(masked_of).collect();
    list.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    Ok(json!(list))
}

pub async fn masked_create(account: &Value, info: &Value) -> ApiResult<Value> {
    let id = masked_account(account).await?;
    let create = json!({
        "state": "enabled",
        "forDomain": crate::json::s(&info["forDomain"], 500),
        "description": crate::json::s(&info["description"], 500),
    });
    let r = api(account, vec![("MaskedEmail/set", json!({ "accountId": id, "create": { "m": create } }), "s")], &[CORE, MASKED]).await?;
    let created = check_set(&r["s"], "creating the masked address")?["created"]["m"].clone();
    if created["email"].as_str().unwrap_or_default().is_empty() {
        return Err(ApiError::new("JMAP: the server did not return the new address", "JMAP"));
    }
    Ok(masked_of(&crate::json::merge(&create, &created)))
}

pub async fn masked_set_state(account: &Value, masked_id: &str, state: &str) -> ApiResult<()> {
    if !["enabled", "disabled", "deleted"].contains(&state) {
        return Err(ApiError::msg("Invalid state"));
    }
    let id = masked_account(account).await?;
    let r = api(account, vec![("MaskedEmail/set", json!({ "accountId": id, "update": { masked_id: { "state": state } } }), "s")], &[CORE, MASKED])
        .await?;
    check_set(&r["s"], "changing the masked address").map(|_| ())
}

/* ---- out-of-office reply (RFC 8621 section 8) ---- */

fn day_bound(d: &str, end: bool) -> Value {
    if d.is_empty() {
        return Value::Null;
    }
    let ms = super::search::day_start_ms(d) + if end { 86_399_000 } else { 0 };
    json!(mime::iso_from_ms(ms).replace(".000Z", "Z"))
}

fn local_day(s: &Value) -> String {
    s.as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub async fn vacation_get(account: &Value) -> ApiResult<Value> {
    let r = api(account, vec![("VacationResponse/get", json!({ "ids": ["singleton"] }), "v")], &[CORE, VACATION]).await?;
    let v = &r["v"]["list"][0];
    Ok(json!({
        "enabled": v["isEnabled"].as_bool().unwrap_or(false), "start": local_day(&v["fromDate"]), "end": local_day(&v["toDate"]),
        "subject": v["subject"].as_str().unwrap_or_default(), "message": v["textBody"].as_str().unwrap_or_default(),
    }))
}

pub async fn vacation_set(account: &Value, v: &Value) -> ApiResult<()> {
    let text = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(|s| json!(s)).unwrap_or(Value::Null);
    let patch = json!({
        "isEnabled": crate::json::truthy(&v["enabled"]),
        "fromDate": day_bound(v["start"].as_str().unwrap_or_default(), false),
        "toDate": day_bound(v["end"].as_str().unwrap_or_default(), true),
        "subject": text("subject"), "textBody": text("message"), "htmlBody": null,
    });
    let using = [CORE, VACATION];
    let cur = api(account, vec![("VacationResponse/get", json!({ "ids": ["singleton"] }), "v")], &using).await?;
    let exists = cur["v"]["list"].as_array().is_some_and(|l| !l.is_empty());
    let args = if exists { json!({ "update": { "singleton": patch } }) } else { json!({ "create": { "singleton": patch } }) };
    let r = api(account, vec![("VacationResponse/set", args, "s")], &using).await?;
    check_set(&r["s"], "storing the out-of-office reply").map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_urls_and_summaries() {
        assert_eq!(session_url(&json!({ "incoming": { "host": "api.example.com", "port": 443, "secure": true } })), "https://api.example.com/.well-known/jmap");
        assert_eq!(session_url(&json!({ "incoming": { "host": "https://x.org/jmap/session" } })), "https://x.org/jmap/session");
        let s = summary(&json!({ "id": "M1", "keywords": { "$seen": true, "work": true }, "messageId": ["a@b"], "from": [{ "name": "A", "email": "a@b" }],
            "header:X-Priority:asText": "1" }));
        assert_eq!(s["tags"], json!(["work"]));
        assert_eq!(s["priority"], "high");
        assert_eq!(s["messageId"], "a@b");
    }
}
