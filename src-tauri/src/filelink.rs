//! Large attachments as links: the file is uploaded to a storage service
//! and the message carries a link instead of the file.
//!
//! Services: WebDAV (upload address + public address), Nextcloud (with a
//! public share link), OneDrive (Microsoft Graph, app folder) and Google
//! Drive (a folder of its own, readable by anyone with the link).
//! Passwords and refresh tokens are stored sealed (store.rs) and never
//! reach the window.

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use crate::state::App;
use base64::Engine;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub const ONEDRIVE_SCOPE: &str = "https://graph.microsoft.com/Files.ReadWrite offline_access openid email";
pub const GDRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file openid email";
/// Upload pieces for OneDrive and Google Drive (a multiple of 320 KiB).
pub const CHUNK: u64 = 320 * 1024 * 32;
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

type Progress<'a> = &'a (dyn Fn(u64, u64) + Send + Sync);

fn fail(message: impl Into<String>, code: &str) -> ApiError {
    let m = message.into();
    ApiError::new(m.clone(), code).var("detail", m)
}

async fn send(rb: reqwest::RequestBuilder) -> ApiResult<reqwest::Response> {
    rb.timeout(TIMEOUT).send().await.map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))
}

async fn ensure_ok(res: reqwest::Response, what: &str) -> ApiResult<reqwest::Response> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|j| j["error"]["message"].as_str().or(j["ocs"]["meta"]["message"].as_str()).map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {status}"));
    let code = if status == 401 || status == 403 { "FILELINK_AUTH" } else { "FILELINK_FAILED" };
    Err(fail(format!("{what}: {detail}"), code))
}

fn basic(user: &str, pass: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}")))
}

/// One path segment, percent-encoded.
fn seg(s: &str) -> String {
    crate::mail::http::enc(s)
}

/// "report.pdf" → "report_20260101120000.pdf" (no clash with earlier uploads).
pub fn upload_name(name: &str) -> String {
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{}_{stamp}{}", &name[..dot], &name[dot..]),
        _ => format!("{name}_{stamp}"),
    }
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().trim().trim_end_matches('/').to_string()
}

/// The whole file as a streamed request body, reporting progress.
async fn file_body(file: &Path, progress: Progress<'_>) -> ApiResult<(reqwest::Body, u64, Arc<AtomicU64>)> {
    let f = tokio::fs::File::open(file).await?;
    let size = f.metadata().await?.len();
    let sent = Arc::new(AtomicU64::new(0));
    let counter = sent.clone();
    let stream = futures_util::stream::unfold(f, move |mut f| {
        let counter = counter.clone();
        async move {
            let mut buf = vec![0u8; 256 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    counter.fetch_add(n as u64, Ordering::Relaxed);
                    Some((Ok::<_, std::io::Error>(buf), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        }
    });
    progress(0, size);
    Ok((reqwest::Body::wrap_stream(stream), size, sent))
}

async fn read_part(f: &mut tokio::fs::File, start: u64, len: u64) -> ApiResult<Vec<u8>> {
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact(&mut buf).await?;
    Ok(buf)
}

/* --- WebDAV and Nextcloud ------------------------------------------------- */

async fn mkcol(url: &str, auth: &str) -> ApiResult<()> {
    let res = send(crate::net::client().request(reqwest::Method::from_bytes(b"MKCOL").expect("method"), url).header("Authorization", auth)).await?;
    if res.status().is_success() || res.status().as_u16() == 405 {
        return Ok(()); // 405: exists already
    }
    ensure_ok(res, "MKCOL").await.map(|_| ())
}

async fn dav_put(url: &str, file: &Path, auth: &str, progress: Progress<'_>) -> ApiResult<()> {
    let (body, size, sent) = file_body(file, progress).await?;
    let done = Arc::new(tokio::sync::Notify::new());
    // Progress while the stream is read.
    let ticker = {
        let done = done.clone();
        async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(250)) => progress(sent.load(Ordering::Relaxed).min(size), size),
                    _ = done.notified() => break,
                }
            }
        }
    };
    let upload = async {
        let r = send(crate::net::client().put(url).header("Authorization", auth).header("Content-Length", size.to_string()).body(body)).await;
        done.notify_one();
        r
    };
    let (res, ()) = tokio::join!(upload, ticker);
    ensure_ok(res?, "Upload").await?;
    progress(size, size);
    Ok(())
}

async fn nextcloud_folder(service: &Value, auth: &str) -> ApiResult<(String, String)> {
    let (url, user) = (s(service, "url"), s(service, "user"));
    if url.is_empty() || user.is_empty() {
        return Err(fail("Server address and user name are needed.", "FILELINK_CONFIG"));
    }
    let folder = Some(s(service, "folder")).filter(|f| !f.is_empty()).unwrap_or_else(|| "Mails".into());
    let dav = format!("{url}/remote.php/dav/files/{}", seg(&user));
    let mut sub = String::new();
    for part in folder.split('/').filter(|p| !p.is_empty()) {
        sub.push('/');
        sub.push_str(&seg(part));
        mkcol(&format!("{dav}{sub}"), auth).await?;
    }
    Ok((format!("{dav}{sub}"), folder))
}

async fn upload_webdav(service: &Value, file: &Path, name: &str, progress: Progress<'_>) -> ApiResult<String> {
    let (url, public) = (s(service, "url"), s(service, "publicUrl"));
    if url.is_empty() || public.is_empty() {
        return Err(fail("Upload address and public address are needed.", "FILELINK_CONFIG"));
    }
    let auth = basic(&s(service, "user"), service["secret"].as_str().unwrap_or_default());
    let target = upload_name(name);
    dav_put(&format!("{url}/{}", seg(&target)), file, &auth, progress).await?;
    Ok(format!("{public}/{}", seg(&target)))
}

async fn upload_nextcloud(service: &Value, file: &Path, name: &str, progress: Progress<'_>) -> ApiResult<String> {
    let auth = basic(&s(service, "user"), service["secret"].as_str().unwrap_or_default());
    let (dir, folder) = nextcloud_folder(service, &auth).await?;
    let target = upload_name(name);
    dav_put(&format!("{dir}/{}", seg(&target)), file, &auth, progress).await?;
    let res = send(
        crate::net::client()
            .post(format!("{}/ocs/v2.php/apps/files_sharing/api/v1/shares?format=json", s(service, "url")))
            .header("Authorization", &auth)
            .header("OCS-APIRequest", "true")
            .header("Accept", "application/json")
            .form(&[("path", format!("/{folder}/{target}")), ("shareType", "3".into()), ("permissions", "1".into())]),
    )
    .await?;
    let j: Value = ensure_ok(res, "Share").await?.json().await.map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))?;
    j["ocs"]["data"]["url"].as_str().map(str::to_string).ok_or_else(|| fail("The server returned no link.", "FILELINK_FAILED"))
}

/// Check a WebDAV or Nextcloud service before it is stored.
pub async fn test_dav(service: &Value) -> ApiResult<()> {
    let auth = basic(&s(service, "user"), service["secret"].as_str().unwrap_or_default());
    if service["type"] == "nextcloud" {
        return nextcloud_folder(service, &auth).await.map(|_| ());
    }
    let (url, public) = (s(service, "url"), s(service, "publicUrl"));
    if url.is_empty() || public.is_empty() {
        return Err(fail("Upload address and public address are needed.", "FILELINK_CONFIG"));
    }
    let res = send(crate::net::client().request(reqwest::Method::from_bytes(b"PROPFIND").expect("method"), &url).header("Authorization", &auth).header("Depth", "0")).await?;
    ensure_ok(res, "WebDAV").await.map(|_| ())
}

/* --- OneDrive -------------------------------------------------------------- */

async fn upload_onedrive(token: &str, file: &Path, name: &str, progress: Progress<'_>) -> ApiResult<String> {
    let mut f = tokio::fs::File::open(file).await?;
    let size = f.metadata().await?.len();
    let target = upload_name(name);
    let session: Value = ensure_ok(
        send(
            crate::net::client()
                .post(format!("https://graph.microsoft.com/v1.0/me/drive/special/approot:/{}:/createUploadSession", seg(&target)))
                .bearer_auth(token)
                .json(&json!({ "item": { "@microsoft.graph.conflictBehavior": "rename" } })),
        )
        .await?,
        "OneDrive",
    )
    .await?
    .json()
    .await
    .map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))?;
    let upload_url = session["uploadUrl"].as_str().ok_or_else(|| fail("OneDrive returned no upload address.", "FILELINK_FAILED"))?;
    let mut item = Value::Null;
    let mut start = 0;
    loop {
        let len = CHUNK.min(size - start);
        let part = read_part(&mut f, start, len).await?;
        let mut rb = crate::net::client().put(upload_url).header("Content-Length", len.to_string());
        if size > 0 {
            rb = rb.header("Content-Range", format!("bytes {start}-{}/{size}", start + len - 1));
        }
        let res = ensure_ok(send(rb.body(part)).await?, "OneDrive").await?;
        progress((start + len).min(size), size);
        if matches!(res.status().as_u16(), 200 | 201) {
            item = res.json().await.unwrap_or(Value::Null);
        }
        start += len;
        if start >= size {
            break;
        }
    }
    let id = item["id"].as_str().ok_or_else(|| fail("OneDrive did not confirm the upload.", "FILELINK_FAILED"))?;
    let link: Value = ensure_ok(
        send(crate::net::client().post(format!("https://graph.microsoft.com/v1.0/me/drive/items/{}/createLink", seg(id))).bearer_auth(token).json(&json!({ "type": "view", "scope": "anonymous" })))
            .await?,
        "OneDrive",
    )
    .await?
    .json()
    .await
    .map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))?;
    link["link"]["webUrl"].as_str().map(str::to_string).ok_or_else(|| fail("The service returned no link.", "FILELINK_FAILED"))
}

/* --- Google Drive ----------------------------------------------------------- */

async fn gdrive_folder(token: &str, name: &str) -> ApiResult<String> {
    let q = format!("name = '{}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false", name.replace('\\', "\\\\").replace('\'', "\\'"));
    let found: Value = ensure_ok(send(crate::net::client().get(format!("https://www.googleapis.com/drive/v3/files?q={}&fields=files(id)", seg(&q))).bearer_auth(token)).await?, "Google Drive")
        .await?
        .json()
        .await
        .map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))?;
    if let Some(id) = found["files"][0]["id"].as_str() {
        return Ok(id.to_string());
    }
    let created: Value = ensure_ok(
        send(crate::net::client().post("https://www.googleapis.com/drive/v3/files?fields=id").bearer_auth(token).json(&json!({ "name": name, "mimeType": "application/vnd.google-apps.folder" }))).await?,
        "Google Drive",
    )
    .await?
    .json()
    .await
    .map_err(|e| fail(e.to_string(), "FILELINK_FAILED"))?;
    created["id"].as_str().map(str::to_string).ok_or_else(|| fail("Google Drive did not create the folder.", "FILELINK_FAILED"))
}

async fn upload_gdrive(token: &str, file: &Path, name: &str, folder: &str, progress: Progress<'_>) -> ApiResult<String> {
    let mut f = tokio::fs::File::open(file).await?;
    let size = f.metadata().await?.len();
    let parent = gdrive_folder(token, if folder.is_empty() { "Mails" } else { folder }).await?;
    let start_res = ensure_ok(
        send(
            crate::net::client()
                .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=resumable&fields=id,webViewLink")
                .bearer_auth(token)
                .header("X-Upload-Content-Length", size.to_string())
                .json(&json!({ "name": upload_name(name), "parents": [parent] })),
        )
        .await?,
        "Google Drive",
    )
    .await?;
    let upload_url = start_res.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string).ok_or_else(|| fail("Google Drive returned no upload address.", "FILELINK_FAILED"))?;
    let mut item = Value::Null;
    let mut at = 0;
    loop {
        let len = CHUNK.min(size - at);
        let part = read_part(&mut f, at, len).await?;
        let mut rb = crate::net::client().put(&upload_url).header("Content-Length", len.to_string());
        if size > 0 {
            rb = rb.header("Content-Range", format!("bytes {at}-{}/{size}", at + len - 1));
        }
        let res = send(rb.body(part)).await?;
        if res.status().as_u16() != 308 {
            item = ensure_ok(res, "Google Drive").await?.json().await.unwrap_or(Value::Null);
        }
        progress((at + len).min(size), size);
        at += len;
        if at >= size {
            break;
        }
    }
    let id = item["id"].as_str().ok_or_else(|| fail("Google Drive did not confirm the upload.", "FILELINK_FAILED"))?.to_string();
    ensure_ok(
        send(crate::net::client().post(format!("https://www.googleapis.com/drive/v3/files/{}/permissions", seg(&id))).bearer_auth(token).json(&json!({ "role": "reader", "type": "anyone" }))).await?,
        "Google Drive",
    )
    .await?;
    Ok(item["webViewLink"].as_str().map(str::to_string).unwrap_or_else(|| format!("https://drive.google.com/file/d/{}/view", seg(&id))))
}

/* --- Entry points ------------------------------------------------------------ */

/// Access tokens of the drives (memory only): service id → (token, valid until).
static TOKENS: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);

fn provider_of(kind: &str) -> (&'static str, &'static str) {
    if kind == "onedrive" { ("microsoft", ONEDRIVE_SCOPE) } else { ("google", GDRIVE_SCOPE) }
}

/// Upload a file: { url, name, size }.
pub async fn upload(app: &AppHandle, service: &Value, file: &Path, progress: Progress<'_>) -> ApiResult<Value> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let size = std::fs::metadata(file)?.len();
    let kind = service["type"].as_str().unwrap_or_default();
    let url = match kind {
        "nextcloud" => upload_nextcloud(service, file, &name, progress).await?,
        "webdav" => upload_webdav(service, file, &name, progress).await?,
        _ => {
            let id = s(service, "id");
            let cached = TOKENS.lock().as_ref().and_then(|m| m.get(&id).cloned()).filter(|(_, until)| *until > Instant::now());
            let token = match cached {
                Some((t, _)) => t,
                None => {
                    let secret = service["secret"].as_str().filter(|x| !x.is_empty()).ok_or_else(|| fail("Please sign in to the service again (Settings).", "FILELINK_AUTH"))?;
                    let (provider, scope) = provider_of(kind);
                    let (access, refresh) = crate::oauth::refresh_with(app, provider, secret, scope).await?;
                    if !refresh.is_empty() && refresh != secret {
                        crate::mail::service::store(app)?.save_filelink(&crate::json::merge(service, &json!({ "secret": refresh })))?;
                    }
                    TOKENS.lock().get_or_insert_with(HashMap::new).insert(id, (access.clone(), Instant::now() + Duration::from_secs(50 * 60)));
                    access
                }
            };
            if kind == "onedrive" { upload_onedrive(&token, file, &name, progress).await? } else { upload_gdrive(&token, file, &name, &s(service, "folder"), progress).await? }
        }
    };
    Ok(json!({ "url": url, "name": name, "size": size }))
}

pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult {
    let app = &ctx.app;
    let store = crate::mail::service::store(app)?;
    Ok(match channel {
        "filelink:list" => store.list_filelinks(),
        "filelink:save" => {
            let service = ctx.arg(0);
            let kept = service["id"].as_str().and_then(|id| store.filelink(id).ok());
            let mut record = service.clone();
            let kind = service["type"].as_str().unwrap_or_default();
            if kind == "onedrive" || kind == "gdrive" {
                // New or "sign in again": a lasting sign-in for the drive.
                let has = kept.as_ref().is_some_and(|k| k["secret"].as_str().is_some_and(|x| !x.is_empty()));
                if !has || crate::json::truthy(&service["signIn"]) {
                    let (provider, scope) = provider_of(kind);
                    let t = crate::oauth::sign_in(app, provider, service["email"].as_str().unwrap_or_default(), "", Some(scope)).await?;
                    record["secret"] = json!(t.refresh_token);
                    record["email"] = json!(if t.email.is_empty() { service["email"].as_str().unwrap_or_default().to_string() } else { t.email });
                }
            } else {
                // WebDAV / Nextcloud: check address and password first.
                let given = ctx.arg(1).as_str().filter(|x| !x.is_empty());
                let pass = given.map(str::to_string).or_else(|| kept.as_ref().and_then(|k| k["secret"].as_str().map(str::to_string))).unwrap_or_default();
                test_dav(&crate::json::merge(service, &json!({ "url": s(service, "url"), "publicUrl": s(service, "publicUrl"), "secret": pass }))).await?;
                if let Some(g) = given {
                    record["secret"] = json!(g);
                }
            }
            if let Some(o) = record.as_object_mut() {
                o.remove("signIn");
                if !o.get("secret").is_some_and(|x| x.as_str().is_some_and(|x| !x.is_empty())) {
                    o.remove("secret");
                }
            }
            json!(store.save_filelink(&record)?)
        }
        "filelink:delete" => {
            store.delete_filelink(&ctx.str(0))?;
            TOKENS.lock().get_or_insert_with(HashMap::new).remove(&ctx.str(0));
            Value::Null
        }
        "filelink:upload" => {
            let file = std::path::PathBuf::from(ctx.str(1));
            if !app.state::<App>().path_allowed(&file) || !file.is_file() {
                return Err(ApiError::new("The file was not found.", "ATTACHMENT_GONE"));
            }
            let service = store.filelink(&ctx.str(0))?;
            let last = Mutex::new(Instant::now() - Duration::from_secs(1));
            let window = ctx.window.clone();
            let shown = ctx.str(1);
            // Progress for the composer, at most four times a second.
            let progress = move |done: u64, total: u64| {
                let mut l = last.lock();
                if l.elapsed() < Duration::from_millis(250) && done < total {
                    return;
                }
                *l = Instant::now();
                use tauri::Emitter;
                let _ = window.emit_to(window.label(), "filelink:progress", json!({ "file": shown, "done": done, "total": total }));
            };
            upload(app, &service, &file, &progress).await?
        }
        _ => return Err(ApiError::new(format!("Unknown request: {channel}"), "NOT_AVAILABLE")),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn names() {
        let n = super::upload_name("Bericht.final.pdf");
        assert!(n.starts_with("Bericht.final_") && n.ends_with(".pdf") && n.len() == "Bericht.final_.pdf".len() + 14);
        assert!(super::upload_name("README").starts_with("README_"));
    }
}
