//! Contacts: the address book of the program and everything around it.
//!
//! * `book`   – contacts.json: saving, searching, duplicates, merging;
//! * `vcard`, `csv` – import and export files;
//! * `remote` – two-way synchronisation with an account's address book
//!   (CardDAV, Google People API, Microsoft Graph);
//! * here    – one-time import from an account, the synchronisation between
//!   installations through a message in a mailbox folder ("Mails"), and the
//!   `contacts:*` channels of the window.

pub mod book;
pub mod csv;
pub mod remote;
pub mod vcard;

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use crate::mail::mime::Addr;
use crate::state::App;
use book::Book;
use parking_lot::Mutex;
use remote::Adapter;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// The address book (one per data folder; opened on first use).
pub fn book(app: &AppHandle) -> &'static Book {
    static BOOK: OnceLock<Book> = OnceLock::new();
    BOOK.get_or_init(|| Book::new(app.state::<App>().data_dir.clone()))
}

/// Is an address in the address book (not counting collected ones)?
pub fn is_contact(app: &AppHandle, address: &str) -> bool {
    !book(app).by_email(address).is_null()
}

/// Domains of all addresses in the address book.
pub fn email_domains(app: &AppHandle) -> HashSet<String> {
    book(app).domains()
}

/// Add people one wrote to (setting "collect recipients").
pub fn collect(app: &AppHandle, people: &[Addr]) {
    let list: Vec<(String, String)> = people.iter().map(|p| (p.name.clone(), p.address.clone())).collect();
    if matches!(book(app).collect(&list), Ok(n) if n > 0) {
        crate::windows::to_all(app, "contacts:changed", Value::Null);
        sync_links_soon(app);
    }
}

/* ------------------------------------------------------------------ */
/* One-time import from an account                                     */
/* ------------------------------------------------------------------ */

const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/contacts.readonly https://www.googleapis.com/auth/contacts.other.readonly openid email";
const MICROSOFT_SCOPE: &str = "https://graph.microsoft.com/Contacts.Read openid email";
/// Providers whose CardDAV address is known.
fn carddav_host(provider: &str) -> Option<&'static str> {
    match provider {
        "icloud" => Some("https://contacts.icloud.com/"),
        "fastmail" => Some("https://carddav.fastmail.com/"),
        _ => None,
    }
}
const MAX_PHOTOS: usize = 1000;

/// A picture from the web as small data URL ("" when there is none).
async fn picture(url: &str, token: Option<&str>) -> Result<String, u16> {
    let mut rb = crate::net::client().get(url).timeout(Duration::from_secs(30));
    if let Some(t) = token {
        rb = rb.bearer_auth(t);
    }
    let Ok(res) = rb.send().await else { return Ok(String::new()) };
    if res.status().as_u16() == 429 {
        return Err(429);
    }
    let ctype = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or_default().to_lowercase();
    if !res.status().is_success() || !ctype.starts_with("image/") {
        return Ok(String::new());
    }
    let bytes = res.bytes().await.unwrap_or_default();
    if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
        return Ok(String::new());
    }
    Ok(book::shrink_image(&bytes).unwrap_or_default())
}

async fn get_json(url: &str, token: &str) -> ApiResult<Value> {
    let res = crate::net::client().get(url).bearer_auth(token).timeout(Duration::from_secs(30)).send().await.map_err(|e| ApiError::new(e.to_string(), "CONNECT"))?;
    let status = res.status();
    if !status.is_success() {
        let text: String = res.text().await.unwrap_or_default().chars().take(300).collect();
        return Err(ApiError::new(format!("The contacts service answered {status}. {text}"), "CONTACTS_SERVER"));
    }
    res.json().await.map_err(|e| ApiError::msg(e.to_string()))
}

async fn google_contacts(token: &str) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut photos = Vec::new();
    let pages = async |base: &str, key: &str, out: &mut Vec<Value>, photos: &mut Vec<(usize, String)>| -> ApiResult<()> {
        let mut page = String::new();
        for _ in 0..50 {
            let url = if page.is_empty() { base.to_string() } else { format!("{base}&pageToken={}", crate::mail::http::enc(&page)) };
            let res = get_json(&url, token).await?;
            for p in res[key].as_array().into_iter().flatten() {
                let photo = p["photos"].as_array().into_iter().flatten().find(|x| !crate::json::truthy(&x["default"]) && x["url"].as_str().is_some_and(|u| u.starts_with("https://")));
                if let Some(u) = photo.and_then(|x| x["url"].as_str()) {
                    photos.push((out.len(), u.to_string()));
                }
                out.push(remote::from_google(p));
            }
            page = res["nextPageToken"].as_str().unwrap_or_default().to_string();
            if page.is_empty() {
                break;
            }
        }
        Ok(())
    };
    pages(
        "https://people.googleapis.com/v1/people/me/connections?pageSize=1000&personFields=names,emailAddresses,phoneNumbers,organizations,addresses,birthdays,urls,biographies,photos",
        "connections",
        &mut out,
        &mut photos,
    )
    .await?;
    // Pictures: the size is part of the address ("=s100"); 160 pixels suffice.
    let size = regex::Regex::new(r"=s\d+(-c)?$").expect("regex");
    let fetched: Vec<(usize, String)> = futures_util::future::join_all(photos.into_iter().take(MAX_PHOTOS).map(|(i, u)| {
        let u = format!("{}=s160", size.replace(&u, ""));
        async move { (i, picture(&u, None).await.unwrap_or_default()) }
    }))
    .await;
    for (i, p) in fetched {
        out[i]["photo"] = json!(p);
    }
    // "Other contacts" (people written to) - not every account allows it.
    let _ = pages("https://people.googleapis.com/v1/otherContacts?pageSize=1000&readMask=names,emailAddresses,phoneNumbers", "otherContacts", &mut out, &mut Vec::new()).await;
    Ok(out)
}

async fn microsoft_contacts(token: &str) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut ids = Vec::new();
    let mut url = "https://graph.microsoft.com/v1.0/me/contacts?$top=500".to_string();
    for _ in 0..50 {
        let res = get_json(&url, token).await?;
        for c in res["value"].as_array().into_iter().flatten() {
            let mut x = remote::from_graph(c);
            x["categories"] = c["categories"].clone();
            ids.push(c["id"].as_str().unwrap_or_default().to_string());
            out.push(x);
        }
        match res["@odata.nextLink"].as_str() {
            Some(n) => url = n.to_string(),
            None => break,
        }
    }
    // Pictures, four at a time; stop when Microsoft asks to slow down.
    let throttled = std::sync::atomic::AtomicBool::new(false);
    for chunk in ids.iter().enumerate().take(MAX_PHOTOS).collect::<Vec<_>>().chunks(4) {
        if throttled.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let results = futures_util::future::join_all(chunk.iter().map(|(i, id)| {
            let url = format!("https://graph.microsoft.com/v1.0/me/contacts/{}/photo/$value", crate::mail::http::enc(id));
            async move { (*i, picture(&url, Some(token)).await) }
        }))
        .await;
        for (i, r) in results {
            match r {
                Ok(p) if !p.is_empty() => out[i]["photo"] = json!(p),
                Err(_) => throttled.store(true, std::sync::atomic::Ordering::Relaxed),
                _ => {}
            }
        }
    }
    Ok(out)
}

async fn carddav_contacts(start: &str, user: &str, pass: &str) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    for b in remote::carddav_books(start, user, pass).await? {
        let a = Adapter::CardDav { book: b["url"].as_str().unwrap_or_default().to_string(), user: user.into(), pass: pass.into() };
        out.extend(a.list().await?.into_iter().map(|e| e.contact));
    }
    Ok(out)
}

fn is_oauth(account: &Value) -> Option<&str> {
    account["oauthProvider"].as_str().filter(|p| *p == "google" || *p == "microsoft")
}

fn login(account: &Value) -> (String, String) {
    let user = account["username"].as_str().filter(|u| !u.is_empty()).or(account["email"].as_str()).unwrap_or_default().to_string();
    (user, account["secret"].as_str().unwrap_or_default().to_string())
}

fn carddav_url(account: &Value, opts: &Value) -> ApiResult<String> {
    let url = carddav_host(account["provider"].as_str().unwrap_or_default()).map(str::to_string).unwrap_or_else(|| opts["url"].as_str().unwrap_or_default().trim().to_string());
    if url.is_empty() {
        return Err(ApiError::new("Please enter the address of the CardDAV server.", "CARDDAV_URL"));
    }
    if !url.to_lowercase().starts_with("https://") {
        return Err(ApiError::new("Only encrypted connections (https) are allowed.", "CARDDAV_HTTPS"));
    }
    if account["authType"] == "oauth2" {
        return Err(ApiError::new("CardDAV needs a password.", "CARDDAV_AUTH"));
    }
    Ok(url)
}

/// Take over the contacts of an account. opts.source: "auto" (the
/// account's address book) or "sent" (people written to); opts.url:
/// CardDAV address for accounts without a known one.
async fn from_account(app: &AppHandle, id: &str, opts: &Value) -> ApiResult<Value> {
    let account = crate::mail::service::open(app, id)?;
    let found: Vec<Value> = if opts["source"] == "sent" {
        crate::mail::service::sent_recipients(app, id, 5000)
            .await?
            .into_iter()
            .map(|p| json!({ "name": p.name, "emails": [{ "type": "other", "value": p.address }] }))
            .collect()
    } else if let Some(provider) = is_oauth(&account) {
        let google = provider == "google";
        let email = account["email"].as_str().unwrap_or_default();
        let t = crate::oauth::sign_in(app, provider, email, "", Some(if google { GOOGLE_SCOPE } else { MICROSOFT_SCOPE })).await?;
        if google { google_contacts(&t.access_token).await? } else { microsoft_contacts(&t.access_token).await? }
    } else {
        let url = carddav_url(&account, opts)?;
        let (user, pass) = login(&account);
        carddav_contacts(&url, &user, &pass).await?
    };
    book(app).import(&found)
}

/* ------------------------------------------------------------------ */
/* Two-way synchronisation with linked accounts                        */
/* ------------------------------------------------------------------ */

/// Access tokens of linked address books (memory only): account → (token, valid until).
static LINK_TOKENS: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);
/// The running synchronisation (they never overlap).
static LINKS_RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Generation of the "soon" timer: only the newest one runs.
static SOON: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn forget_token(id: &str) {
    if let Some(m) = LINK_TOKENS.lock().as_mut() {
        m.remove(id);
    }
}

async fn adapter_for(app: &AppHandle, id: &str, link: &Value) -> ApiResult<Adapter> {
    let kind = link["kind"].as_str().unwrap_or_default();
    if kind == "carddav" {
        let account = crate::mail::service::open(app, id)?;
        let (user, pass) = login(&account);
        return Ok(Adapter::CardDav { book: link["book"].as_str().unwrap_or_default().to_string(), user, pass });
    }
    let cached = LINK_TOKENS.lock().as_ref().and_then(|m| m.get(id).cloned()).filter(|(_, until)| *until > Instant::now());
    let token = match cached {
        Some((t, _)) => t,
        None => {
            let refresh = link["token"].as_str().filter(|t| !t.is_empty()).ok_or_else(|| ApiError::new("Please link the address book again.", "CONTACTS_AUTH"))?;
            let scope = if kind == "google" { remote::GOOGLE_RW_SCOPE } else { remote::MICROSOFT_RW_SCOPE };
            let (access, new_refresh) = crate::oauth::refresh_with(app, kind, refresh, scope).await.map_err(|e| {
                let m = e.message.to_lowercase();
                if m.contains("invalid_grant") || m.contains("unauthorized") || m.contains("consent") { ApiError::new(e.message, "CONTACTS_AUTH") } else { e }
            })?;
            // Microsoft rotates refresh tokens: keep the new one.
            if !new_refresh.is_empty() && new_refresh != refresh {
                let mut l = link.clone();
                l["token"] = json!(new_refresh);
                crate::mail::service::store(app)?.set_contacts_link(id, Some(&l))?;
            }
            LINK_TOKENS.lock().get_or_insert_with(HashMap::new).insert(id.to_string(), (access.clone(), Instant::now() + Duration::from_secs(50 * 60)));
            access
        }
    };
    Ok(if kind == "google" { Adapter::Google { token } } else { Adapter::Microsoft { token } })
}

fn update_link(app: &AppHandle, id: &str, change: Value) {
    let Ok(store) = crate::mail::service::store(app) else { return };
    if let Some(l) = store.contacts_link(id) {
        let _ = store.set_contacts_link(id, Some(&crate::json::merge(&l, &change)));
    }
}

/// Synchronise one linked account and remember the outcome.
async fn sync_link(app: &AppHandle, id: &str) -> ApiResult<Option<Value>> {
    let Some(link) = crate::mail::service::store(app)?.contacts_link(id) else { return Ok(None) };
    let result = async {
        let adapter = adapter_for(app, id, &link).await?;
        remote::sync_link(book(app), &app.state::<App>().data_dir, id, &adapter).await
    }
    .await;
    let out = match result {
        Ok(stats) => {
            update_link(app, id, json!({ "lastSync": crate::mail::mime::now_iso(), "lastError": "", "stats": stats }));
            if stats["pulled"].as_u64().unwrap_or(0) + stats["deleted"].as_u64().unwrap_or(0) > 0 {
                crate::windows::to_all(app, "contacts:changed", Value::Null);
            }
            Ok(Some(stats))
        }
        Err(e) => {
            if e.code == "CONTACTS_AUTH" {
                forget_token(id);
            }
            let code = if e.code.is_empty() { e.message.chars().take(300).collect() } else { e.code.clone() };
            update_link(app, id, json!({ "lastError": code }));
            Err(e)
        }
    };
    crate::windows::to_all(app, "contacts:links", Value::Null);
    out
}

fn linked_accounts(app: &AppHandle) -> Vec<String> {
    let Ok(store) = crate::mail::service::store(app) else { return Vec::new() };
    store.list_accounts().as_array().into_iter().flatten().filter_map(|a| a["id"].as_str()).filter(|id| store.contacts_link(id).is_some()).map(str::to_string).collect()
}

/// All linked accounts one after the other. `rethrow`: the first error goes
/// to the caller (user action); otherwise errors are only remembered.
pub async fn sync_links(app: &AppHandle, rethrow: bool) -> ApiResult<Value> {
    let _running = LINKS_RUNNING.lock().await;
    let mut total = json!({ "pulled": 0, "pushed": 0, "deleted": 0, "conflicts": 0, "accounts": 0, "errors": 0 });
    for id in linked_accounts(app) {
        match sync_link(app, &id).await {
            Ok(Some(stats)) => {
                total["accounts"] = json!(total["accounts"].as_u64().unwrap_or(0) + 1);
                for k in ["pulled", "pushed", "deleted", "conflicts"] {
                    total[k] = json!(total[k].as_u64().unwrap_or(0) + stats[k].as_u64().unwrap_or(0));
                }
            }
            Ok(None) => {}
            Err(e) if rethrow => return Err(e),
            Err(_) => total["errors"] = json!(total["errors"].as_u64().unwrap_or(0) + 1),
        }
    }
    Ok(total)
}

/// After a change in the address book: synchronise 15 seconds later
/// (further changes in between move the time on).
pub fn sync_links_soon(app: &AppHandle) {
    let generation = SOON.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        if SOON.load(std::sync::atomic::Ordering::SeqCst) == generation && !linked_accounts(&app).is_empty() {
            let _ = sync_links(&app, false).await;
        }
    });
}

/// Every 30 minutes while the program runs.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30 * 60)).await;
            let _ = sync_links(&app, false).await;
        }
    });
}

/// Create a link and run the first synchronisation. CardDAV servers with
/// several address books first answer { books }; the window then calls
/// again with opts.book.
async fn link(app: &AppHandle, id: &str, opts: &Value) -> ApiResult<Value> {
    let account = crate::mail::service::open(app, id)?;
    let store = crate::mail::service::store(app)?;
    if let Some(provider) = is_oauth(&account) {
        let google = provider == "google";
        // A sign-in of its own: the mail token may not touch the address book.
        let scope = if google { remote::GOOGLE_RW_SCOPE } else { remote::MICROSOFT_RW_SCOPE };
        let t = crate::oauth::sign_in(app, provider, account["email"].as_str().unwrap_or_default(), "", Some(scope)).await?;
        store.set_contacts_link(id, Some(&json!({ "kind": provider, "book": "", "token": t.refresh_token, "lastError": "" })))?;
        LINK_TOKENS.lock().get_or_insert_with(HashMap::new).insert(id.to_string(), (t.access_token, Instant::now() + Duration::from_secs(50 * 60)));
    } else {
        let mut book_url = opts["book"].as_str().unwrap_or_default().trim().to_string();
        if book_url.is_empty() {
            let url = carddav_url(&account, opts)?;
            let (user, pass) = login(&account);
            let books = remote::carddav_books(&url, &user, &pass).await?;
            if books.len() > 1 {
                return Ok(json!({ "books": books }));
            }
            book_url = books[0]["url"].as_str().unwrap_or_default().to_string();
        }
        if !book_url.to_lowercase().starts_with("https://") {
            return Err(ApiError::new("Only encrypted connections (https) are allowed.", "CARDDAV_HTTPS"));
        }
        // A different address book: the old state does not belong to it.
        if store.contacts_link(id).is_none_or(|l| l["book"] != book_url) {
            remote::forget(&app.state::<App>().data_dir, id);
        }
        store.set_contacts_link(id, Some(&json!({ "kind": "carddav", "book": book_url, "lastError": "" })))?;
    }
    let stats = {
        let _running = LINKS_RUNNING.lock().await;
        sync_link(app, id).await?
    };
    Ok(json!({ "linked": true, "stats": stats }))
}

/// Remove an account's link (also when the account is deleted).
pub fn unlink(app: &AppHandle, id: &str) {
    if let Ok(store) = crate::mail::service::store(app) {
        let _ = store.set_contacts_link(id, None);
    }
    remote::forget(&app.state::<App>().data_dir, id);
    forget_token(id);
}

/* ------------------------------------------------------------------ */
/* Synchronisation between installations through a mailbox             */
/* ------------------------------------------------------------------ */

/// The address book travels as JSON attachment of one message in this
/// folder of the chosen account; every installation reads the newest one,
/// takes over newer contacts and writes a fresh message.
const SYNC_FOLDER: &str = "Mails";
const SYNC_SUBJECT: &str = "Mails address book";
const SYNC_FORMAT: &str = "mails-contacts";
const SYNC_FILE: &str = "mails-contacts.json";

fn build_sync_message(email: &str, list: &[Value]) -> ApiResult<Vec<u8>> {
    let data = serde_json::to_vec(&json!({ "format": SYNC_FORMAT, "version": 1, "updated": crate::mail::mime::now_iso(), "contacts": list }))?;
    let msg = mail_builder::MessageBuilder::new()
        .from(email)
        .to(email)
        .subject(SYNC_SUBJECT)
        .text_body("This message holds the address book of AUTEVICO Bureau Mails for synchronising it between installations. Please do not delete it.")
        .attachment("application/json", SYNC_FILE, data);
    msg.write_to_vec().map_err(|e| ApiError::msg(e.to_string()))
}

fn read_sync_message(raw: &[u8]) -> Option<Vec<Value>> {
    let parsed = crate::mail::mime::parse(raw);
    let att = parsed.attachments.iter().find(|a| a.filename == SYNC_FILE)?;
    let data: Value = serde_json::from_slice(&att.content).ok()?;
    (data["format"] == SYNC_FORMAT).then(|| data["contacts"].as_array().cloned()).flatten()
}

async fn mailbox_sync(app: &AppHandle) -> ApiResult<Value> {
    use crate::mail::service as svc;
    let id = svc::settings(app)["contactsSync"]["accountId"].as_str().unwrap_or_default().to_string();
    if id.is_empty() {
        return Err(ApiError::new("No account is chosen for the synchronisation.", "SYNC_NO_ACCOUNT"));
    }
    let account = svc::open(app, &id)?;
    let folder = svc::ensure_folder(app, &id, SYNC_FOLDER).await?;
    let list = svc::list_messages(app, &id, &folder, 0, "").await?;
    let mut ours: Vec<Value> = list["messages"].as_array().into_iter().flatten().filter(|m| m["subject"] == SYNC_SUBJECT).cloned().collect();
    ours.sort_by(|a, b| b["date"].as_str().unwrap_or_default().cmp(a["date"].as_str().unwrap_or_default()));
    let mut received = false;
    for m in &ours {
        let Ok(raw) = svc::raw_message(app, &id, &folder, &m["uid"]).await else { continue };
        if let Some(list) = read_sync_message(&raw) {
            book(app).merge_remote(&list)?;
            received = true;
            break;
        }
    }
    let raw = build_sync_message(account["email"].as_str().unwrap_or_default(), &book(app).all())?;
    svc::append_raw(app, &id, &folder, &raw, &json!({ "seen": true })).await?;
    for m in &ours {
        let _ = svc::expunge_raw(app, &id, &folder, &m["uid"]).await;
    }
    Ok(json!({ "contacts": book(app).list().len(), "received": received }))
}

/* ------------------------------------------------------------------ */
/* Channels                                                            */
/* ------------------------------------------------------------------ */

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect()
}

pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult {
    let app = &ctx.app;
    let b = book(app);
    Ok(match channel {
        "contacts:list" => json!(b.list()),
        "contacts:save" => b.save_contact(ctx.arg(0))?,
        "contacts:delete" => {
            b.delete(&strings(ctx.arg(0)))?;
            Value::Null
        }
        "contacts:suggest" => json!(b.suggest(&ctx.str(0), 8)),
        "contacts:byEmail" => b.by_email(&ctx.str(0)),
        "contacts:duplicates" => json!(b.duplicates()),
        "contacts:merge" => b.merge(&strings(ctx.arg(0)), ctx.arg(1))?,
        "contacts:distinct" => {
            b.mark_distinct(&strings(ctx.arg(0)))?;
            Value::Null
        }
        "contacts:photos" => b.photos(),
        "contacts:pickPhoto" => {
            let Some(path) = crate::system::open_dialog(ctx, Some(("Images", &["jpg", "jpeg", "png", "gif", "webp", "bmp"]))).await else { return Ok(Value::Null) };
            if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(u64::MAX) > 30 * 1024 * 1024 {
                return Ok(Value::Null);
            }
            let bytes = std::fs::read(&path)?;
            let photo = tokio::task::spawn_blocking(move || book::shrink_image(&bytes)).await.ok().flatten();
            json!(photo.ok_or_else(|| ApiError::new("Not a picture", "NOT_IMAGE"))?)
        }
        "contacts:add" => {
            let people: Vec<Value> =
                ctx.arg(0).as_array().into_iter().flatten().map(|p| json!({ "name": p["name"].as_str().unwrap_or_default(), "emails": [{ "type": "other", "value": p["address"].as_str().unwrap_or_default() }] })).collect();
            b.import(&people)?
        }
        "contacts:import" => {
            let files = crate::system::open_dialog_many(ctx, Some(("vCard / CSV", &["vcf", "vcard", "csv"]))).await;
            if files.is_empty() {
                return Ok(Value::Null);
            }
            let mut found = Vec::new();
            for f in files {
                if std::fs::metadata(&f).map(|m| m.len()).unwrap_or(u64::MAX) > 50 * 1024 * 1024 {
                    continue;
                }
                let bytes = std::fs::read(&f)?;
                let text = String::from_utf8(bytes.clone()).unwrap_or_else(|_| encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned());
                let csv = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv"));
                found.extend(if csv { csv::parse(&text) } else { vcard::parse(&text) });
            }
            b.import(&found)?
        }
        "contacts:export" => {
            let is_csv = ctx.str(0) == "csv";
            let ext = if is_csv { "csv" } else { "vcf" };
            let name = format!("Mails-{}.{ext}", chrono::Local::now().format("%Y-%m-%d"));
            let filter: (&str, &[&str]) = if is_csv { ("CSV", &["csv"]) } else { ("vCard", &["vcf"]) };
            let Some(path) = crate::system::save_dialog(ctx, &name, Some(filter)).await else { return Ok(json!(false)) };
            let pick: HashSet<String> = strings(ctx.arg(1)).into_iter().collect();
            let list: Vec<Value> = b.list().into_iter().filter(|c| pick.is_empty() || pick.contains(c["uid"].as_str().unwrap_or_default())).collect();
            let text = if is_csv { csv::export(&list) } else { vcard::export(&list) };
            crate::store::write_atomic(&path, text.as_bytes())?;
            json!(list.len())
        }
        "contacts:fromAccount" => from_account(app, &ctx.str(0), ctx.arg(1)).await?,
        "contacts:link" => link(app, &ctx.str(0), ctx.arg(1)).await?,
        "contacts:unlink" => {
            unlink(app, &ctx.str(0));
            json!(true)
        }
        "contacts:links" => {
            let store = crate::mail::service::store(app)?;
            let list: Vec<Value> = store
                .list_accounts()
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| {
                    let id = a["id"].as_str()?;
                    let mut l = store.contacts_link(id)?;
                    if let Some(o) = l.as_object_mut() {
                        o.remove("token");
                    }
                    let out = json!({ "accountId": id, "name": if a["name"].as_str().is_some_and(|n| !n.is_empty()) { a["name"].clone() } else { a["email"].clone() }, "email": a["email"] });
                    Some(crate::json::merge(&out, &l))
                })
                .collect();
            json!(list)
        }
        "contacts:syncLinks" => sync_links(app, true).await?,
        "contacts:sync" => mailbox_sync(app).await?,
        _ => return Err(ApiError::new(format!("Unknown request: {channel}"), "NOT_AVAILABLE")),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn sync_message_round_trip() {
        let list = vec![serde_json::json!({ "uid": "a", "name": "X" })];
        let raw = super::build_sync_message("me@example.org", &list).unwrap();
        assert_eq!(super::read_sync_message(&raw).unwrap(), list);
    }
}
