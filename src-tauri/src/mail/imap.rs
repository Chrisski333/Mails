//! IMAP accounts (Gmail, Outlook.com, Exchange, iCloud and any IMAP server).
//!
//! One kept connection per account serves the user's requests, one after
//! the other; background downloads for the offline cache use a separate,
//! read-only connection, so they never wait for - or delay - what the user
//! does, and never mark messages as read.
//!
//! Time limits only catch connections that hang (no answer at all): after
//! a network change a kept connection can look usable while nothing
//! arrives any more. A connection idle for a while must first answer a
//! NOOP; a command without answer drops the connection, and reading
//! requests are tried once more on a new one.
//!
//! Only encrypted connections are used: TLS from the start (port 993) or
//! STARTTLS; a server without either is refused.
//!
//! Folder paths are kept as the server names them (modified UTF-7,
//! RFC 3501); the names shown are decoded.

use super::conn::{Auth, io_error};
use super::mime;
use crate::error::{ApiError, ApiResult};
use async_imap::imap_proto::BodyStructure;
use async_imap::types::{Fetch, Flag, NameAttribute};
use futures_util::TryStreamExt;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// A boxed future of an operation on a connection (see `with_conn`).
type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

type Session = async_imap::Session<TlsStream<TcpStream>>;

/// Uids per FETCH command when a page is large.
const FETCH_CHUNK: usize = 500;
/// A kept connection unused for longer than this is checked before use.
const IDLE_CHECK: Duration = Duration::from_secs(30);
/// How long the check (NOOP) may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// A normal command (list, flags, move, delete, ...).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// A full-text search, which the server may need long for.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
/// A download: at least this, plus time for the size (slow connections).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// Uploads: at least this many bytes per second.
const UPLOAD_MIN_RATE: u64 = 10 * 1024;

/// Header fields the list needs (summary, priority).
const LIST_HEADERS: &str = "FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES X-PRIORITY IMPORTANCE PRIORITY X-MSMAIL-PRIORITY";

/// A connected session and what is known about it.
pub struct Conn {
    session: Session,
    caps: HashSet<String>,
    selected: Option<String>,
    uid_validity: Option<u32>,
    permanent_flags: Vec<String>,
    last_use: Instant,
}

impl Conn {
    fn has(&self, cap: &str) -> bool {
        self.caps.contains(&cap.to_ascii_uppercase())
    }
    fn gmail(&self) -> bool {
        self.has("X-GM-EXT-1")
    }
}

type Slot = Arc<tokio::sync::Mutex<Option<Conn>>>;
/// Kept connections, one per account.
static POOL: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn slot(id: &str) -> Slot {
    POOL.lock().entry(id.to_string()).or_default().clone()
}

/* ------------------------------------------------------------------ */
/* Errors                                                              */
/* ------------------------------------------------------------------ */

fn imap_error(e: async_imap::error::Error, host: &str) -> ApiError {
    use async_imap::error::Error::*;
    match e {
        Io(io) => io_error(io, host),
        ConnectionLost => ApiError::new("The connection to the server was lost.", "CONNECT").var("detail", "connection lost"),
        No(text) | Bad(text) => {
            let t = text.trim().to_string();
            if t.to_ascii_uppercase().contains("NONEXISTENT") || t.to_ascii_lowercase().contains("not found") {
                ApiError::new(t.clone(), "NOT_FOUND").var("detail", t)
            } else {
                ApiError::new(t.clone(), "IMAP").var("detail", t)
            }
        }
        Append => ApiError::new("The server did not store the message.", "IMAP"),
        other => ApiError::new(other.to_string(), "IMAP"),
    }
}

fn timeout_error() -> ApiError {
    ApiError::new("The server did not answer in time.", "ETIMEDOUT")
}

/// Errors after which the connection is not used again.
fn broken(e: &ApiError) -> bool {
    matches!(e.code.as_str(), "ETIMEDOUT" | "CONNECT" | "TLS")
}

/* ------------------------------------------------------------------ */
/* Modified UTF-7 (RFC 3501 5.1.3) for folder names                    */
/* ------------------------------------------------------------------ */

/// Decode a folder name from the server.
pub fn utf7_decode(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i + 1..];
        let Some(end) = rest.find('-') else {
            out.push('&');
            continue;
        };
        let chunk = &rest[..end];
        rest = &rest[end + 1..];
        if chunk.is_empty() {
            out.push('&');
            continue;
        }
        let b64 = chunk.replace(',', "/");
        match base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.as_bytes()) {
            Ok(bytes) => {
                let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                out.push_str(&String::from_utf16_lossy(&units));
            }
            Err(_) => {
                out.push('&');
                out.push_str(chunk);
                out.push('-');
            }
        }
    }
    out.push_str(rest);
    out
}

/// Encode a folder name for the server.
pub fn utf7_encode(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        out.push('&');
        out.push_str(&base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes).replace('/', ","));
        out.push('-');
        pending.clear();
    };
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

/* ------------------------------------------------------------------ */
/* Connecting                                                          */
/* ------------------------------------------------------------------ */

struct XOAuth2(String);
impl async_imap::Authenticator for XOAuth2 {
    type Response = String;
    fn process(&mut self, _: &[u8]) -> String {
        self.0.clone()
    }
}

/// Open and sign in a new connection.
async fn connect(app: &AppHandle, account: &Value) -> ApiResult<Conn> {
    let inc = &account["incoming"];
    let host = inc["host"].as_str().unwrap_or_default().trim().to_string();
    let port = crate::json::num(&inc["port"]).unwrap_or(993.0) as u16;
    let secure = crate::json::truthy(&inc["secure"]);
    if host.is_empty() {
        return Err(ApiError::new("No server is set.", "SERVER_NOT_FOUND").var("host", ""));
    }
    let auth: Auth = super::conn::auth_for(app, account).await?;
    let open = async {
        let tcp = crate::net::tcp(&host, port).await.map_err(|e| io_error(e, &host))?;
        let tls = if secure {
            crate::net::tls(tcp, &host).await.map_err(|e| io_error(e, &host))?
        } else {
            // STARTTLS on the plain connection first.
            let mut plain = async_imap::Client::new(tcp);
            plain.read_response().await.map_err(|e| io_error(e, &host))?;
            plain
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(|_| ApiError::new("The server offers no encryption (STARTTLS).", "CONNECT").var("detail", "STARTTLS"))?;
            crate::net::tls(plain.into_inner(), &host).await.map_err(|e| io_error(e, &host))?
        };
        let mut client = async_imap::Client::new(tls);
        if secure {
            client.read_response().await.map_err(|e| io_error(e, &host))?;
        }
        let session = match &auth.token {
            Some(_) => client.authenticate("XOAUTH2", XOAuth2(auth.xoauth2())).await,
            None => client.login(&auth.user, &auth.pass).await,
        }
        .map_err(|(e, _)| {
            let detail = e.to_string();
            match e {
                async_imap::error::Error::Io(io) => io_error(io, &host),
                _ => ApiError::new(detail.clone(), "AUTH_FAILED").var("detail", detail),
            }
        })?;
        Ok::<_, ApiError>(session)
    };
    let mut session = tokio::time::timeout(Duration::from_secs(45), open).await.map_err(|_| timeout_error())??;
    let caps: HashSet<String> = session
        .capabilities()
        .await
        .map(|c| {
            c.iter()
                .map(|c| match c {
                    async_imap::types::Capability::Imap4rev1 => "IMAP4REV1".to_string(),
                    async_imap::types::Capability::Auth(a) => format!("AUTH={}", a.to_ascii_uppercase()),
                    async_imap::types::Capability::Atom(a) => a.to_ascii_uppercase(),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Conn { session, caps, selected: None, uid_validity: None, permanent_flags: Vec::new(), last_use: Instant::now() })
}

/// Run `op` on the account's kept connection (opened when needed).
/// `read`: may be tried again on a new connection when the old one broke.
async fn with_conn<'a, T>(
    app: &AppHandle,
    account: &Value,
    limit: Duration,
    read: bool,
    op: impl Fn(Conn) -> BoxFut<'a, (Conn, ApiResult<T>)>,
) -> ApiResult<T> {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    let slot = slot(&id);
    let mut guard = slot.lock().await;
    for attempt in 0..2 {
        // Check a connection that was idle for a while.
        if let Some(c) = guard.as_mut() {
            if c.last_use.elapsed() > IDLE_CHECK {
                let ok = matches!(tokio::time::timeout(CHECK_TIMEOUT, c.session.noop()).await, Ok(Ok(())));
                if !ok {
                    *guard = None;
                }
            }
        }
        if guard.is_none() {
            match connect(app, account).await {
                Ok(c) => *guard = Some(c),
                Err(e) => {
                    if account["authType"] == "oauth2" {
                        crate::oauth::invalidate(&id);
                    }
                    return Err(e);
                }
            }
        }
        // The connection goes into the operation and comes back with the
        // result; after a timeout it is gone (and dropped: broken anyway).
        let conn = guard.take().expect("connected");
        let result = match tokio::time::timeout(limit, op(conn)).await {
            Ok((mut c, result)) => {
                c.last_use = Instant::now();
                while c.session.unsolicited_responses.try_recv().is_ok() {}
                *guard = Some(c);
                result
            }
            Err(_) => Err(timeout_error()),
        };
        match result {
            Err(e) if broken(&e) => {
                *guard = None;
                if read && attempt == 0 {
                    continue;
                }
                return Err(e);
            }
            other => return other,
        }
    }
    Err(timeout_error())
}

/// Select a folder on the connection (if not selected yet).
async fn select(c: &mut Conn, folder: &str, host: &str) -> ApiResult<()> {
    if c.selected.as_deref() == Some(folder) {
        return Ok(());
    }
    c.selected = None;
    let mb = c.session.select(folder).await.map_err(|e| imap_error(e, host))?;
    c.uid_validity = mb.uid_validity;
    c.permanent_flags = mb.permanent_flags.iter().map(flag_name).collect();
    c.selected = Some(folder.to_string());
    Ok(())
}

fn host_of(account: &Value) -> String {
    account["incoming"]["host"].as_str().unwrap_or_default().to_string()
}

fn flag_name(f: &Flag<'_>) -> String {
    match f {
        Flag::Seen => "\\Seen".into(),
        Flag::Answered => "\\Answered".into(),
        Flag::Flagged => "\\Flagged".into(),
        Flag::Deleted => "\\Deleted".into(),
        Flag::Draft => "\\Draft".into(),
        Flag::Recent => "\\Recent".into(),
        Flag::MayCreate => "\\*".into(),
        Flag::Custom(s) => s.to_string(),
    }
}

/* ------------------------------------------------------------------ */
/* Folders                                                             */
/* ------------------------------------------------------------------ */

fn role_of(path: &str, attrs: &[NameAttribute<'_>]) -> &'static str {
    if path.eq_ignore_ascii_case("INBOX") {
        return "inbox";
    }
    for a in attrs {
        match a {
            NameAttribute::Sent => return "sent",
            NameAttribute::Drafts => return "drafts",
            NameAttribute::Trash => return "trash",
            NameAttribute::Junk => return "junk",
            NameAttribute::Archive => return "archive",
            NameAttribute::Flagged => return "flagged",
            NameAttribute::All => return "all",
            NameAttribute::Extension(e) => match e.to_ascii_lowercase().as_str() {
                "\\sent" => return "sent",
                "\\drafts" => return "drafts",
                "\\trash" => return "trash",
                "\\junk" | "\\spam" => return "junk",
                "\\archive" => return "archive",
                _ => {}
            },
            _ => {}
        }
    }
    "folder"
}

pub async fn list_folders(app: &AppHandle, account: &Value) -> ApiResult<Vec<Value>> {
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT, true, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        let names: Vec<_> = c
            .session
            .list(Some(""), Some("*"))
            .await
            .map_err(|e| imap_error(e, &host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, &host))?;
        let mut out = Vec::new();
        for n in &names {
            if n.attributes().iter().any(|a| matches!(a, NameAttribute::NoSelect) || matches!(a, NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\NonExistent"))) {
                continue;
            }
            let path = n.name().to_string();
            let delim = n.delimiter().unwrap_or("").to_string();
            let decoded = utf7_decode(&path);
            let name = if delim.is_empty() { decoded.clone() } else { decoded.rsplit(delim.as_str()).next().unwrap_or(&decoded).to_string() };
            let depth = if delim.is_empty() { 0 } else { path.matches(delim.as_str()).count() };
            out.push(json!({
                "path": path, "name": if path.eq_ignore_ascii_case("INBOX") { "Inbox".to_string() } else { name },
                "role": role_of(&path, n.attributes()), "unseen": 0, "delimiter": delim, "depth": depth
            }));
        }
        // Unread counts (STATUS for every folder; the selected one is not asked).
        for f in out.iter_mut() {
            let path = f["path"].as_str().unwrap_or_default().to_string();
            if let Ok(mb) = c.session.status(&path, "(UNSEEN)").await {
                f["unseen"] = json!(mb.unseen.unwrap_or(0));
            }
        }
        Ok(out)
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Delimiter of the account's folder hierarchy.
async fn delimiter(c: &mut Conn, host: &str) -> ApiResult<String> {
    let names: Vec<_> = c
        .session
        .list(Some(""), Some("%"))
        .await
        .map_err(|e| imap_error(e, host))?
        .try_collect()
        .await
        .map_err(|e| imap_error(e, host))?;
    Ok(names.iter().find_map(|n| n.delimiter().map(str::to_string)).unwrap_or_else(|| "/".into()))
}

pub async fn create_folder(app: &AppHandle, account: &Value, parent: &str, name: &str) -> ApiResult<String> {
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        let path = if parent.is_empty() {
            utf7_encode(name)
        } else {
            format!("{parent}{}{}", delimiter(c, &host).await?, utf7_encode(name))
        };
        c.session.create(&path).await.map_err(|e| imap_error(e, &host))?;
        let _ = c.session.subscribe(&path).await;
        Ok(path)
    }
        .await;
        (conn, r)
    }))
    .await
}

pub async fn rename_folder(app: &AppHandle, account: &Value, path: &str, name: &str) -> ApiResult<String> {
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        let delim = delimiter(c, &host).await?;
        let target = match path.rfind(delim.as_str()) {
            Some(i) if !delim.is_empty() => format!("{}{delim}{}", &path[..i], utf7_encode(name)),
            _ => utf7_encode(name),
        };
        if c.selected.as_deref() == Some(path) {
            let _ = c.session.close().await;
            c.selected = None;
        }
        c.session.rename(path, &target).await.map_err(|e| imap_error(e, &host))?;
        let _ = c.session.subscribe(&target).await;
        Ok(target)
    }
        .await;
        (conn, r)
    }))
    .await
}

pub async fn delete_folder(app: &AppHandle, account: &Value, path: &str) -> ApiResult<()> {
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        if c.selected.as_deref() == Some(path) {
            let _ = c.session.close().await;
            c.selected = None;
        }
        c.session.delete(path).await.map_err(|e| imap_error(e, &host))
    }
        .await;
        (conn, r)
    }))
    .await
}

/* ------------------------------------------------------------------ */
/* Messages                                                            */
/* ------------------------------------------------------------------ */

/// Does a BODYSTRUCTURE contain files (not pictures of the HTML body)?
fn has_attachments(node: &BodyStructure<'_>, in_related: bool) -> bool {
    let common = match node {
        BodyStructure::Multipart { common, bodies, .. } => {
            let related = in_related || common.ty.subtype.eq_ignore_ascii_case("related");
            return bodies.iter().any(|b| has_attachments(b, related));
        }
        BodyStructure::Basic { common, .. } | BodyStructure::Text { common, .. } | BodyStructure::Message { common, .. } => common,
    };
    let ty = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
    let disposition = common.disposition.as_ref().map(|d| d.ty.to_ascii_lowercase()).unwrap_or_default();
    if disposition == "attachment" {
        return true;
    }
    let param = |list: &Option<Vec<(std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>)>>, k: &str| {
        list.as_ref().is_some_and(|l| l.iter().any(|(n, _)| n.eq_ignore_ascii_case(k)))
    };
    let named = param(&common.ty.params, "name") || common.disposition.as_ref().is_some_and(|d| param(&d.params, "filename"));
    if in_related || disposition == "inline" {
        return false;
    }
    if ty.starts_with("text/") {
        return named;
    }
    ty == "message/rfc822"
        || named
        || ["application/", "audio/", "video/", "image/"].iter().any(|p| ty.starts_with(p))
}

/// Tags: keywords (no system flags) and Gmail labels.
fn tags_of(f: &Fetch) -> Vec<String> {
    let mut out: Vec<String> = f.flags().filter_map(|fl| match fl {
        Flag::Custom(s) if !s.starts_with('\\') => Some(s.to_string()),
        _ => None,
    }).collect();
    if let Some(labels) = f.gmail_labels() {
        out.extend(labels.iter().filter(|l| !l.starts_with('\\')).map(|l| utf7_decode(l)));
    }
    out
}

fn summary(f: &Fetch) -> Value {
    let header = f.header().unwrap_or_default();
    let p = mime::parse_headers(header);
    let date = p.date.clone().or_else(|| f.internal_date().map(|d| mime::iso_from_ms(d.timestamp_millis()))).unwrap_or_else(mime::now_iso);
    let flags: Vec<Flag<'_>> = f.flags().collect();
    json!({
        "uid": f.uid.unwrap_or(0),
        "subject": p.subject,
        "from": p.from.first().map(mime::Addr::to_json).unwrap_or_else(|| json!({})),
        "to": mime::addrs_json(&p.to),
        "date": date,
        "seen": flags.contains(&Flag::Seen),
        "flagged": flags.contains(&Flag::Flagged),
        "answered": flags.contains(&Flag::Answered),
        "size": f.size.unwrap_or(0),
        "hasAttachments": f.bodystructure().is_some_and(|b| has_attachments(b, false)),
        "priority": p.priority(),
        "messageId": p.message_id,
        "inReplyTo": p.in_reply_to,
        "threadId": "",
        "tags": tags_of(f),
    })
}

/// Compact uid set ("1:5,9,12:14").
fn uid_set(uids: &[u32]) -> String {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            i += 1;
            end = sorted[i];
        }
        out.push(if start == end { start.to_string() } else { format!("{start}:{end}") });
        i += 1;
    }
    out.join(",")
}

fn uid_of(v: &Value) -> ApiResult<u32> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .map(|n| n as u32)
        .filter(|n| *n > 0)
        .ok_or_else(|| ApiError::new("Message not found", "NOT_FOUND"))
}

/// One page of a folder, newest first.
pub async fn list_messages(app: &AppHandle, account: &Value, folder: &str, page: u64, query: &str, page_size: Option<u64>) -> ApiResult<Value> {
    let host = host_of(account);
    let limit = if query.is_empty() { COMMAND_TIMEOUT } else { SEARCH_TIMEOUT };
    let host = &host;
    with_conn(app, account, limit, true, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        let fresh = c.selected.as_deref() != Some(folder);
        select(c, folder, &host).await?;
        // NOOP collects pending updates (new messages) of an open mailbox.
        if page == 0 && !fresh {
            c.session.noop().await.map_err(|e| imap_error(e, &host))?;
        }
        let criteria = if query.is_empty() {
            "ALL".to_string()
        } else {
            let q = super::search::parse(query);
            if q.imap_needs_utf8() { format!("CHARSET UTF-8 {}", q.to_imap()) } else { q.to_imap() }
        };
        let mut uids: Vec<u32> = c.session.uid_search(&criteria).await.map_err(|e| imap_error(e, &host))?.into_iter().collect();
        uids.sort_unstable_by(|a, b| b.cmp(a));
        let total = uids.len();
        let slice = super::page_of(uids, page, page_size);
        let gmail = c.gmail();
        let fields = format!(
            "(UID FLAGS RFC822.SIZE INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS ({LIST_HEADERS})]{})",
            if gmail { " X-GM-LABELS" } else { "" }
        );
        let mut messages = Vec::new();
        for chunk in slice.chunks(FETCH_CHUNK) {
            let fetched: Vec<Fetch> = c
                .session
                .uid_fetch(uid_set(chunk), &fields)
                .await
                .map_err(|e| imap_error(e, &host))?
                .try_collect()
                .await
                .map_err(|e| imap_error(e, &host))?;
            messages.extend(fetched.iter().filter(|f| f.uid.is_some()).map(summary));
        }
        messages.sort_by(|a, b| b["uid"].as_u64().cmp(&a["uid"].as_u64()));
        Ok(json!({ "total": total, "messages": messages, "validity": c.uid_validity.map(|v| v.to_string()) }))
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Download a message source.
pub async fn raw_message(app: &AppHandle, account: &Value, folder: &str, uid: &Value) -> ApiResult<Vec<u8>> {
    let host = host_of(account);
    let uid = uid_of(uid)?;
    let host = &host;
    let uid = &uid;
    with_conn(app, account, DOWNLOAD_TIMEOUT, true, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        let fetched: Vec<Fetch> = c
            .session
            .uid_fetch(uid.to_string(), "(UID BODY.PEEK[])")
            .await
            .map_err(|e| imap_error(e, &host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, &host))?;
        fetched
            .iter()
            .find(|f| f.uid == Some(*uid))
            .and_then(|f| f.body().map(<[u8]>::to_vec))
            .ok_or_else(|| ApiError::new("Message not found", "NOT_FOUND"))
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Download several sources on a separate read-only connection (offline cache).
pub async fn raw_many(app: &AppHandle, account: &Value, folder: &str, uids: &[u32]) -> ApiResult<Vec<(u32, Vec<u8>)>> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let host = host_of(account);
    let mut c = connect(app, account).await?;
    let work = async {
        c.session.examine(folder).await.map_err(|e| imap_error(e, &host))?;
        let fetched: Vec<Fetch> = c
            .session
            .uid_fetch(uid_set(uids), "(UID BODY.PEEK[])")
            .await
            .map_err(|e| imap_error(e, &host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, &host))?;
        Ok::<_, ApiError>(fetched.iter().filter_map(|f| Some((f.uid?, f.body()?.to_vec()))).collect())
    };
    let out = tokio::time::timeout(DOWNLOAD_TIMEOUT, work).await.unwrap_or_else(|_| Err(timeout_error()));
    let _ = tokio::time::timeout(Duration::from_secs(5), c.session.logout()).await;
    out
}

/// Run a STORE and read its answers.
async fn store(c: &mut Conn, host: &str, uids: &str, what: &str) -> ApiResult<()> {
    let _: Vec<Fetch> = c
        .session
        .uid_store(uids, what)
        .await
        .map_err(|e| imap_error(e, host))?
        .try_collect()
        .await
        .map_err(|e| imap_error(e, host))?;
    Ok(())
}

/// Junk keywords: Thunderbird uses Junk/NonJunk, Apple Mail and many
/// servers $Junk/$NotJunk; server spam filters learn from them.
const JUNK: &str = "$Junk Junk";
const NOT_JUNK: &str = "$NotJunk NonJunk";

pub async fn set_flags(app: &AppHandle, account: &Value, folder: &str, uid: &Value, flags: &Value) -> ApiResult<()> {
    let host = host_of(account);
    let uid = uid_of(uid)?.to_string();
    let host = &host;
    let uid = &uid;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        for (k, v) in flags.as_object().into_iter().flatten() {
            let on = crate::json::truthy(v);
            let sign = if on { "+" } else { "-" };
            match k.as_str() {
                "seen" => store(c, &host, &uid, &format!("{sign}FLAGS.SILENT (\\Seen)")).await?,
                "flagged" => store(c, &host, &uid, &format!("{sign}FLAGS.SILENT (\\Flagged)")).await?,
                "answered" => store(c, &host, &uid, &format!("{sign}FLAGS.SILENT (\\Answered)")).await?,
                // RFC 3503: a read receipt was sent (or refused). Servers
                // without free keywords refuse it (harmless).
                "mdnSent" if on => {
                    let _ = store(c, &host, &uid, "+FLAGS.SILENT ($MDNSent)").await;
                }
                "junk" => {
                    let (add, remove) = if on { (JUNK, NOT_JUNK) } else { (NOT_JUNK, JUNK) };
                    let _ = store(c, &host, &uid, &format!("+FLAGS.SILENT ({add})")).await;
                    let _ = store(c, &host, &uid, &format!("-FLAGS.SILENT ({remove})")).await;
                }
                _ => {}
            }
        }
        Ok(())
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Quote an IMAP atom or string.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Add and remove tags: keywords on plain IMAP servers (tag.keyword, like
/// Thunderbird's $label1), labels on Gmail (tag.name). Returns the tags
/// afterwards.
pub async fn set_tags(app: &AppHandle, account: &Value, folder: &str, uid: &Value, add: &[Value], remove: &[Value]) -> ApiResult<Vec<String>> {
    let host = host_of(account);
    let uid = uid_of(uid)?;
    let host = &host;
    let uid = &uid;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        let gmail = c.gmail();
        if !gmail && !c.permanent_flags.is_empty() && !c.permanent_flags.iter().any(|f| f == "\\*") {
            return Err(ApiError::new("The server does not store tags (keywords).", "TAGS_UNSUPPORTED"));
        }
        let pick = |list: &[Value]| -> Vec<String> {
            let mut v: Vec<String> = list
                .iter()
                .filter_map(|t| if gmail { t["name"].as_str() } else { t["keyword"].as_str() })
                .filter(|s| !s.is_empty())
                .map(|s| if gmail { quoted(&utf7_encode(s)) } else { s.chars().filter(|c| !"(){ %*\"\\]".contains(*c)).collect() })
                .collect();
            v.dedup();
            v
        };
        let item = if gmail { "X-GM-LABELS" } else { "FLAGS" };
        let (a, r) = (pick(add), pick(remove));
        if !a.is_empty() {
            store(c, &host, &uid.to_string(), &format!("+{item}.SILENT ({})", a.join(" "))).await?;
        }
        if !r.is_empty() {
            store(c, &host, &uid.to_string(), &format!("-{item}.SILENT ({})", r.join(" "))).await?;
        }
        let fetched: Vec<Fetch> = c
            .session
            .uid_fetch(uid.to_string(), if gmail { "(UID FLAGS X-GM-LABELS)" } else { "(UID FLAGS)" })
            .await
            .map_err(|e| imap_error(e, &host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, &host))?;
        Ok(fetched.iter().find(|f| f.uid == Some(*uid)).map(tags_of).unwrap_or_default())
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Move a message (MOVE, or COPY + delete). The new uid is not known
/// (null): the caller finds the message again when needed.
pub async fn move_message(app: &AppHandle, account: &Value, folder: &str, uid: &Value, target: &str) -> ApiResult<Value> {
    let host = host_of(account);
    let uid = uid_of(uid)?.to_string();
    let host = &host;
    let uid = &uid;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        if c.has("MOVE") {
            c.session.uid_mv(&uid, target).await.map_err(|e| imap_error(e, &host))?;
        } else {
            c.session.uid_copy(&uid, target).await.map_err(|e| imap_error(e, &host))?;
            store(c, &host, &uid, "+FLAGS.SILENT (\\Deleted)").await?;
            expunge_uids(c, &host, &uid).await?;
        }
        Ok(Value::Null)
    }
        .await;
        (conn, r)
    }))
    .await
}

async fn expunge_uids(c: &mut Conn, host: &str, uids: &str) -> ApiResult<()> {
    if c.has("UIDPLUS") {
        let _: Vec<_> = c
            .session
            .uid_expunge(uids)
            .await
            .map_err(|e| imap_error(e, host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, host))?;
    } else {
        let _: Vec<_> = c
            .session
            .expunge()
            .await
            .map_err(|e| imap_error(e, host))?
            .try_collect()
            .await
            .map_err(|e| imap_error(e, host))?;
    }
    Ok(())
}

/// Delete a message permanently.
pub async fn expunge(app: &AppHandle, account: &Value, folder: &str, uid: &Value) -> ApiResult<()> {
    let host = host_of(account);
    let uid = uid_of(uid)?.to_string();
    let host = &host;
    let uid = &uid;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        store(c, &host, &uid, "+FLAGS.SILENT (\\Deleted)").await?;
        expunge_uids(c, &host, &uid).await
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Store a message in a folder (APPEND). The uid is not reported here;
/// the caller finds the message by its Message-ID when needed.
pub async fn append(app: &AppHandle, account: &Value, folder: &str, raw: &[u8], flags: &Value) -> ApiResult<Value> {
    let host = host_of(account);
    let mut list = Vec::new();
    for (k, f) in [("seen", "\\Seen"), ("draft", "\\Draft"), ("flagged", "\\Flagged")] {
        if crate::json::truthy(&flags[k]) {
            list.push(f);
        }
    }
    let flag_text = format!("({})", list.join(" "));
    let limit = COMMAND_TIMEOUT.max(Duration::from_secs(raw.len() as u64 / UPLOAD_MIN_RATE));
    let host = &host;
    let flag_text = &flag_text;
    with_conn(app, account, limit, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        c.session.append(folder, Some(&flag_text), None, raw).await.map_err(|e| imap_error(e, &host))?;
        Ok(Value::Null)
    }
        .await;
        (conn, r)
    }))
    .await
}

pub async fn find_by_message_id(app: &AppHandle, account: &Value, folder: &str, message_id: &str) -> ApiResult<Value> {
    let host = host_of(account);
    let id = message_id.trim().trim_start_matches('<').trim_end_matches('>').replace(['"', '\\'], "");
    if id.is_empty() {
        return Ok(Value::Null);
    }
    let host = &host;
    let id = &id;
    with_conn(app, account, COMMAND_TIMEOUT, true, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        // A new search must see messages appended meanwhile.
        c.selected = None;
        select(c, folder, &host).await?;
        let uids = c.session.uid_search(format!("HEADER Message-ID \"{id}\"")).await.map_err(|e| imap_error(e, &host))?;
        Ok(uids.into_iter().max().map(|u| json!(u)).unwrap_or(Value::Null))
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Delete all messages that arrived more than `days` days ago (0 = all).
pub async fn purge_older(app: &AppHandle, account: &Value, folder: &str, days: i64) -> ApiResult<usize> {
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT * 4, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        select(c, folder, &host).await?;
        let query = if days > 0 {
            let d = chrono::Utc::now() - chrono::Duration::days(days);
            format!("BEFORE {}", d.format("%-d-%b-%Y"))
        } else {
            "ALL".into()
        };
        let uids: Vec<u32> = c.session.uid_search(&query).await.map_err(|e| imap_error(e, &host))?.into_iter().collect();
        if uids.is_empty() {
            return Ok(0);
        }
        let set = uid_set(&uids);
        store(c, &host, &set, "+FLAGS.SILENT (\\Deleted)").await?;
        expunge_uids(c, &host, &set).await?;
        Ok(uids.len())
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Storage used on the server (RFC 2087), or null.
pub async fn quota(app: &AppHandle, account: &Value) -> ApiResult<Value> {
    with_conn(app, account, COMMAND_TIMEOUT, true, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        if !c.has("QUOTA") {
            return Ok(Value::Null);
        }
        let Ok((_, quotas)) = c.session.get_quota_root("INBOX").await else { return Ok(Value::Null) };
        for q in quotas {
            for r in q.resources {
                if matches!(r.name, async_imap::types::QuotaResourceName::Storage) && r.limit > 0 {
                    return Ok(json!({ "used": r.usage * 1024, "limit": r.limit * 1024 }));
                }
            }
        }
        Ok(Value::Null)
    }
        .await;
        (conn, r)
    }))
    .await
}

/// Send through SMTP; providers that do not file sent mail themselves get
/// a copy in the sent folder.
pub async fn send(app: &AppHandle, account: &Value, from: &str, to: &[String], wire: &[u8], copy: &[u8], sent_folder: Option<&str>) -> ApiResult<()> {
    super::smtp::send(app, account, from, to, wire).await?;
    let smtp_host = account["smtp"]["host"].as_str().unwrap_or_default().to_lowercase();
    let auto_files = account["provider"] == "gmail" || smtp_host.contains("office365") || smtp_host.contains("outlook");
    if let (false, Some(folder)) = (auto_files, sent_folder) {
        append(app, account, folder, copy, &json!({ "seen": true })).await?;
    }
    Ok(())
}

/// Check the account: sign-in, the inbox (Outlook.com accepts a login and
/// only fails on the first mailbox access) and the outgoing server.
pub async fn test(app: &AppHandle, account: &Value) -> ApiResult<()> {
    close(account["id"].as_str().unwrap_or_default()).await;
    let host = host_of(account);
    let host = &host;
    with_conn(app, account, COMMAND_TIMEOUT, false, move |mut conn: Conn| Box::pin(async move {
        let r: ApiResult<_> = async {
        let c = &mut conn;
        c.session.status("INBOX", "(MESSAGES)").await.map_err(|e| imap_error(e, &host)).map(|_| ())
    }
        .await;
        (conn, r)
    }))
    .await?;
    super::smtp::verify(app, account).await
}

/// Close the kept connection of an account.
pub async fn close(account_id: &str) {
    let slot = POOL.lock().remove(account_id);
    if let Some(slot) = slot {
        if let Ok(mut g) = tokio::time::timeout(Duration::from_secs(5), slot.lock()).await {
            if let Some(mut c) = g.take() {
                let _ = tokio::time::timeout(Duration::from_secs(5), c.session.logout()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf7_and_uid_sets() {
        assert_eq!(utf7_decode("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(utf7_encode("Entwürfe"), "Entw&APw-rfe");
        assert_eq!(utf7_encode("A&B"), "A&-B");
        assert_eq!(utf7_decode("A&-B"), "A&B");
        assert_eq!(utf7_decode(&utf7_encode("日本語 📧")), "日本語 📧");
        assert_eq!(uid_set(&[5, 1, 2, 3, 9, 10]), "1:3,5,9:10");
    }
}

/// Push notification of new mail (IMAP IDLE, RFC 2177) on a connection of
/// its own: returns when the connection ends, so the caller can retry.
/// `notify` is called whenever the inbox holds more messages than before.
pub async fn watch_inbox(app: &AppHandle, account: &Value, notify: &(dyn Fn() + Send + Sync)) -> ApiResult<()> {
    let host = host_of(account);
    let mut session = connect(app, account).await?.session;
    let mut exists = session.examine("INBOX").await.map_err(|e| ApiError::new(e.to_string(), "IMAP"))?.exists;
    loop {
        let mut idle = session.idle();
        idle.init().await.map_err(|e| ApiError::new(e.to_string(), "IMAP"))?;
        // Servers drop idle connections after 30 minutes (RFC 2177): renew earlier.
        let (wait, _stop) = idle.wait_with_timeout(Duration::from_secs(25 * 60));
        let result = wait.await.map_err(|e| ApiError::new(e.to_string(), "IMAP"))?;
        session = tokio::time::timeout(COMMAND_TIMEOUT, idle.done()).await.map_err(|_| timeout_error())?.map_err(|e| ApiError::new(e.to_string(), "IMAP"))?;
        if matches!(result, async_imap::extensions::idle::IdleResponse::NewData(_)) {
            let now = tokio::time::timeout(COMMAND_TIMEOUT, session.examine("INBOX"))
                .await
                .map_err(|_| timeout_error())?
                .map_err(|e| ApiError::new(format!("{host}: {e}"), "IMAP"))?
                .exists;
            if now > exists {
                notify();
            }
            exists = now;
        }
    }
}
