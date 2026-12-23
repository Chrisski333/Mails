//! Browser sign-in (OAuth 2 with PKCE) for Gmail and Microsoft.
//!
//! * **Google, desktop** - the system browser opens Google's page; the
//!   answer comes back to a short-lived server on the loopback address
//!   (`http://127.0.0.1:<random port>`), as Google requires for desktop apps.
//! * **Microsoft, desktop** - Microsoft's page opens in a window of the
//!   program with a private (incognito) cookie store; the redirect to
//!   `http://localhost` is caught before it is loaded.
//! * **iOS and Android** - the system browser opens the page; the answer
//!   comes back as a link into the app (custom URL scheme): Google's
//!   "reversed client ID" scheme, for Microsoft
//!   `com.autevico.bureau.mails://oauth`. These need the mobile client IDs
//!   (see README, "OAuth2 setup").
//!
//! Client IDs come from the settings (own registration), from the
//! environment at run time, or are built in at build time from
//! MAILS_GOOGLE_CLIENT_ID, MAILS_GOOGLE_CLIENT_SECRET, MAILS_MS_CLIENT_ID
//! (plus MAILS_GOOGLE_IOS_CLIENT_ID / MAILS_GOOGLE_ANDROID_CLIENT_ID for the
//! mobile apps). None of them is stored in the repository.
//!
//! Only the refresh token is stored (sealed, see secrets.rs); access tokens
//! live in memory and are renewed shortly before they expire.

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use crate::state::App;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use parking_lot::Mutex;
use rand::RngExt;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};

/// Endpoints and default permissions of a provider.
struct Endpoint {
    auth: &'static str,
    token: &'static str,
    scope: &'static str,
}

const GOOGLE: Endpoint = Endpoint {
    auth: "https://accounts.google.com/o/oauth2/v2/auth",
    token: "https://oauth2.googleapis.com/token",
    scope: "https://mail.google.com/ openid email",
};
const MICROSOFT: Endpoint = Endpoint {
    auth: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
    token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
    scope: "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access openid email",
};
/// Microsoft accounts that use the Graph API instead of IMAP/SMTP.
const MICROSOFT_GRAPH_SCOPE: &str =
    "https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.Send offline_access openid email";
/// Redirect of the mobile apps for Microsoft.
pub const MOBILE_REDIRECT: &str = "com.autevico.bureau.mails://oauth";

fn endpoint(provider: &str) -> &'static Endpoint {
    if provider == "google" { &GOOGLE } else { &MICROSOFT }
}

/// Permissions asked for: Microsoft Graph accounts need other ones.
pub fn scope_for(provider: &str, api: &str) -> &'static str {
    if provider == "microsoft" && api == "graph" { MICROSOFT_GRAPH_SCOPE } else { endpoint(provider).scope }
}

/// Plausible client IDs: Microsoft a GUID, Google "….apps.googleusercontent.com".
fn valid_client(provider: &str, id: &str) -> bool {
    if provider == "google" {
        id.strip_suffix(".apps.googleusercontent.com")
            .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
    } else {
        let parts: Vec<&str> = id.split('-').collect();
        parts.len() == 5
            && [8usize, 4, 4, 4, 12]
                .iter()
                .zip(&parts)
                .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_hexdigit()))
    }
}

/// Client ID and secret built into this copy (set by the release workflow).
fn built_in(provider: &str) -> (Option<&'static str>, Option<&'static str>) {
    if provider != "google" {
        return (option_env!("MAILS_MS_CLIENT_ID"), None);
    }
    if cfg!(target_os = "ios") {
        (option_env!("MAILS_GOOGLE_IOS_CLIENT_ID"), None)
    } else if cfg!(target_os = "android") {
        (option_env!("MAILS_GOOGLE_ANDROID_CLIENT_ID"), None)
    } else {
        (option_env!("MAILS_GOOGLE_CLIENT_ID"), option_env!("MAILS_GOOGLE_CLIENT_SECRET"))
    }
}

/// Which providers have a client ID built in (the account dialog then
/// does not ask for one).
pub fn built_in_clients() -> Value {
    let ok = |p: &str| built_in(p).0.is_some_and(|id| valid_client(p, id.trim()));
    json!({ "google": ok("google"), "microsoft": ok("microsoft") })
}

/// A usable client registration.
struct Client {
    id: String,
    secret: String,
}

/// Own registration from the settings first, then the environment, then
/// the built-in one.
fn client_for(app: &AppHandle, provider: &str) -> ApiResult<Client> {
    let o = app.state::<App>().store().map(|s| s.settings()["oauth"].clone()).unwrap_or(Value::Null);
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let (bid, bsecret) = built_in(provider);
    let candidates: Vec<(String, String)> = if provider == "google" {
        vec![
            (text(&o["googleClientId"]), text(&o["googleClientSecret"])),
            (env("MAILS_GOOGLE_CLIENT_ID"), env("MAILS_GOOGLE_CLIENT_SECRET")),
            (bid.unwrap_or_default().into(), bsecret.unwrap_or_default().into()),
        ]
    } else {
        vec![
            (text(&o["microsoftClientId"]), String::new()),
            (env("MAILS_MS_CLIENT_ID"), String::new()),
            (bid.unwrap_or_default().into(), String::new()),
        ]
    };
    for (id, secret) in candidates {
        let id = id.trim().to_string();
        if valid_client(provider, &id) {
            return Ok(Client { id, secret: secret.trim().to_string() });
        }
    }
    let name = if provider == "google" { "Google" } else { "Microsoft" };
    Err(ApiError::new(format!("No OAuth2 client ID configured for {name}."), "NO_CLIENT_ID").var("provider", name))
}

fn random_b64(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::rng().fill(&mut b[..]);
    B64URL.encode(b)
}

/// POST to the token endpoint; `invalid_grant` means "sign in again".
async fn token_request(provider: &str, params: &[(&str, &str)]) -> ApiResult {
    let res = crate::net::client()
        .post(endpoint(provider).token)
        .form(params)
        .send()
        .await
        .map_err(|e| ApiError::new(e.to_string(), "CONNECT"))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["error_description"]
            .as_str()
            .map(|d| d.split("\r\n").next().unwrap_or(d).to_string())
            .or_else(|| body["error"].as_str().map(String::from))
            .unwrap_or_else(|| format!("Token request failed ({})", status.as_u16()));
        let code = if body["error"] == "invalid_grant" { "REAUTH" } else { "TOKEN" };
        return Err(ApiError::new(msg, code));
    }
    Ok(body)
}

/// Token request with the client's id (and secret, Google desktop only).
async fn token_with(provider: &str, client: &Client, extra: &[(&str, &str)]) -> ApiResult {
    let mut params: Vec<(&str, &str)> = vec![("client_id", client.id.as_str())];
    if !client.secret.is_empty() {
        params.push(("client_secret", client.secret.as_str()));
    }
    params.extend_from_slice(extra);
    token_request(provider, &params).await
}

/// The address in the ID token (who actually signed in).
pub fn email_from_id_token(id_token: &str) -> String {
    let Some(payload) = id_token.split('.').nth(1) else { return String::new() };
    let Ok(bytes) = B64URL.decode(payload.trim_end_matches('=')) else { return String::new() };
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    v["email"].as_str().or_else(|| v["preferred_username"].as_str()).unwrap_or_default().to_lowercase()
}

fn cancelled(msg: &str) -> ApiError {
    ApiError::new(msg, "SIGNIN_CANCELLED")
}

/// The authorization code of a redirect (state checked).
fn code_from_redirect(url: &url::Url, state: &str) -> ApiResult<String> {
    let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if q.get("state").map(String::as_str) != Some(state) {
        return Err(ApiError::msg("Invalid OAuth state"));
    }
    if let Some(e) = q.get("error") {
        return Err(ApiError::msg(q.get("error_description").cloned().unwrap_or_else(|| e.clone())));
    }
    q.get("code")
        .cloned()
        .ok_or_else(|| ApiError::new("The provider returned no authorization code.", "NO_AUTH_CODE"))
}

/// The page the browser shows after the loopback redirect.
#[cfg(desktop)]
fn result_page(ok: bool) -> String {
    format!(
        r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>AUTEVICO Bureau Mails</title></head>
<body style="font-family:system-ui,sans-serif;text-align:center;padding-top:4em">
<h2 style="color:{}">{}</h2><p>You can close this window and return to AUTEVICO Bureau Mails.</p></body></html>"#,
        if ok { "#0066cc" } else { "#c62828" },
        if ok { "Sign-in successful" } else { "Sign-in failed" }
    )
}

/// Google on the desktop: system browser, answer to a loopback server.
#[cfg(desktop)]
async fn loopback_redirect(app: &AppHandle, make_url: impl FnOnce(&str) -> String) -> ApiResult<(url::Url, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}");
    crate::open_url(app, &make_url(&redirect))?;
    let accept = async {
        loop {
            let (mut sock, _) = listener.accept().await?;
            let mut buf = vec![0u8; 16384];
            let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut buf))
                .await
                .unwrap_or(Ok(0))
                .unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
            let url = url::Url::parse(&format!("http://127.0.0.1{path}")).ok();
            let hit = url
                .as_ref()
                .is_some_and(|u| u.path() == "/" && u.query_pairs().any(|(k, _)| k == "code" || k == "error"));
            if let (true, Some(url)) = (hit, url) {
                return Ok::<_, ApiError>((url, sock));
            }
            // favicon.ico and the like
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
        }
    };
    let (url, mut sock) = tokio::time::timeout(Duration::from_secs(300), accept)
        .await
        .map_err(|_| cancelled("Sign-in timed out"))??;
    let ok = url.query_pairs().any(|(k, _)| k == "code");
    let page = result_page(ok);
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.shutdown().await;
    Ok((url, redirect))
}

/// Microsoft on the desktop: the page in a window of the program with a
/// private cookie store; the redirect to http://localhost is caught.
#[cfg(desktop)]
async fn window_redirect(app: &AppHandle, auth_url: &str, redirect: &str, title: &str) -> ApiResult<url::Url> {
    use std::sync::Arc;
    type Slot = Arc<Mutex<Option<tokio::sync::oneshot::Sender<Option<url::Url>>>>>;
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<url::Url>>();
    let slot: Slot = Arc::new(Mutex::new(Some(tx)));
    let target = url::Url::parse(redirect).map_err(|e| ApiError::msg(e.to_string()))?;
    let start = url::Url::parse(auth_url).map_err(|e| ApiError::msg(e.to_string()))?;
    let label = format!("oauth-{}", uuid::Uuid::new_v4().simple());
    let nav_slot = slot.clone();
    let win = tauri::WebviewWindowBuilder::new(app, &label, tauri::WebviewUrl::External(start))
        .title(title)
        .inner_size(520.0, 720.0)
        .incognito(true)
        .on_navigation(move |url| {
            let hit = url.scheme() == target.scheme() && url.host_str() == target.host_str();
            if hit {
                if let Some(s) = nav_slot.lock().take() {
                    let _ = s.send(Some(url.clone()));
                }
                return false;
            }
            // Only the https pages of the sign-in belong in this window.
            url.scheme() == "https" || url.scheme() == "about"
        })
        .build()
        .map_err(|e| ApiError::msg(e.to_string()))?;
    let close_slot = slot.clone();
    win.on_window_event(move |e| {
        if let tauri::WindowEvent::Destroyed = e {
            if let Some(s) = close_slot.lock().take() {
                let _ = s.send(None);
            }
        }
    });
    let got = tokio::time::timeout(Duration::from_secs(900), rx).await.ok().and_then(|r| r.ok()).flatten();
    let _ = win.destroy();
    got.ok_or_else(|| cancelled("The sign-in window was closed."))
}

/* ---- mobile: the answer comes back through a link into the app ---- */

type Waiting = HashMap<String, tokio::sync::oneshot::Sender<url::Url>>;
/// Sign-ins waiting for their redirect (state → sender).
static WAITING: LazyLock<Mutex<Waiting>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// A link into the app arrived: finish the matching sign-in. Returns
/// whether it was an OAuth answer.
pub fn deep_link(_app: &AppHandle, link: &str) -> bool {
    let Ok(url) = url::Url::parse(link) else { return false };
    let state = url.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.to_string()).unwrap_or_default();
    match WAITING.lock().remove(&state) {
        Some(tx) => {
            let _ = tx.send(url);
            true
        }
        None => false,
    }
}

#[cfg(mobile)]
async fn app_link_redirect(app: &AppHandle, auth_url: &str, state: &str) -> ApiResult<url::Url> {
    use tauri_plugin_opener::OpenerExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    WAITING.lock().insert(state.to_string(), tx);
    app.opener().open_url(auth_url, None::<&str>).map_err(|e| ApiError::msg(e.to_string()))?;
    let got = tokio::time::timeout(Duration::from_secs(600), rx).await;
    WAITING.lock().remove(state);
    got.ok().and_then(|r| r.ok()).ok_or_else(|| cancelled("Sign-in timed out"))
}

/// Google's mobile redirect: the client ID reversed as URL scheme.
#[cfg(mobile)]
fn google_mobile_redirect(client_id: &str) -> String {
    let rev: Vec<&str> = client_id.split('.').rev().collect();
    format!("{}:/oauth2redirect", rev.join("."))
}

/// Tokens of a finished sign-in.
pub struct Tokens {
    pub refresh_token: String,
    pub access_token: String,
    pub email: String,
}

/// Sign in with the browser. With `scope` other permissions are asked for
/// once (contacts, file sharing, out-of-office); otherwise those of the
/// mail account (`api` "graph" for Microsoft Graph accounts).
pub async fn sign_in(app: &AppHandle, provider: &str, login_hint: &str, api: &str, scope: Option<&str>) -> ApiResult<Tokens> {
    let provider = if provider == "google" { "google" } else { "microsoft" };
    let client = client_for(app, provider)?;
    let ep = endpoint(provider);
    let scope = scope.unwrap_or_else(|| scope_for(provider, api)).to_string();
    let verifier = random_b64(32);
    let challenge = B64URL.encode(sha2::Sha256::digest(verifier.as_bytes()));
    let state = random_b64(16);
    let auth_url = |redirect: &str| -> String {
        let mut u = url::Url::parse(ep.auth).expect("static endpoint");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("client_id", &client.id)
                .append_pair("response_type", "code")
                .append_pair("redirect_uri", redirect)
                .append_pair("scope", &scope)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state);
            if !login_hint.is_empty() {
                q.append_pair("login_hint", login_hint);
            }
            if provider == "google" {
                // offline + consent: Google only then returns a refresh token
                q.append_pair("access_type", "offline").append_pair("prompt", "consent");
            } else {
                q.append_pair("prompt", "select_account");
            }
        }
        u.to_string()
    };

    #[cfg(desktop)]
    let (url, redirect) = if provider == "microsoft" {
        let redirect = "http://localhost".to_string();
        let u = window_redirect(app, &auth_url(&redirect), &redirect, "Microsoft – AUTEVICO Bureau Mails").await?;
        (u, redirect)
    } else {
        loopback_redirect(app, |r| auth_url(r)).await?
    };
    #[cfg(mobile)]
    let (url, redirect) = {
        let redirect = if provider == "google" { google_mobile_redirect(&client.id) } else { MOBILE_REDIRECT.to_string() };
        (app_link_redirect(app, &auth_url(&redirect), &state).await?, redirect)
    };

    let code = code_from_redirect(&url, &state)?;
    let tokens = token_with(
        provider,
        &client,
        &[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("code_verifier", verifier.as_str()),
            ("scope", scope.as_str()),
        ],
    )
    .await?;
    let refresh = tokens["refresh_token"].as_str().unwrap_or_default().to_string();
    if refresh.is_empty() {
        return Err(ApiError::new("The provider did not return a refresh token.", "NO_REFRESH_TOKEN"));
    }
    Ok(Tokens {
        refresh_token: refresh,
        access_token: tokens["access_token"].as_str().unwrap_or_default().to_string(),
        email: email_from_id_token(tokens["id_token"].as_str().unwrap_or_default()),
    })
}

/// accounts:oauth - sign in for an account: the secret to store and the
/// address that was really chosen in the browser.
pub async fn sign_in_for_account(ctx: &Ctx, provider: &str, email: &str, api: &str) -> ApiResult {
    let t = sign_in(&ctx.app, provider, email, api, None).await?;
    Ok(json!({ "secret": json!({ "refreshToken": t.refresh_token }).to_string(), "email": t.email }))
}

/// A fresh access token with a stored refresh token and other permissions
/// (contacts, file sharing). Returns (access token, possibly new refresh token).
pub async fn refresh_with(app: &AppHandle, provider: &str, refresh_token: &str, scope: &str) -> ApiResult<(String, String)> {
    let client = client_for(app, provider)?;
    let t = token_with(
        provider,
        &client,
        &[("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("scope", scope)],
    )
    .await?;
    let access = t["access_token"].as_str().unwrap_or_default().to_string();
    let refresh = t["refresh_token"].as_str().unwrap_or(refresh_token).to_string();
    Ok((access, refresh))
}

/* ---- access tokens of the mail accounts ---- */

static TOKENS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Renewals one at a time, so parallel requests share one result.
static REFRESHING: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Forget the access token of an account (after "invalid token").
pub fn invalidate(account_id: &str) {
    TOKENS.lock().remove(account_id);
}

fn cached(id: &str) -> Option<String> {
    TOKENS.lock().get(id).filter(|(_, until)| *until > Instant::now()).map(|(t, _)| t.clone())
}

/// A valid access token for an account signed in with the browser
/// (`account` as `Store::account` returns it, secret decrypted).
pub async fn access_token(app: &AppHandle, account: &Value) -> ApiResult<String> {
    let id = account["id"].as_str().unwrap_or_default().to_string();
    if let Some(t) = cached(&id) {
        return Ok(t);
    }
    let _guard = REFRESHING.lock().await;
    if let Some(t) = cached(&id) {
        return Ok(t);
    }
    let email = account["email"].as_str().unwrap_or_default();
    let reauth = |e: ApiError| e.var("email", email).var("detail", "");
    let secret: Value = serde_json::from_str(account["secret"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
    let refresh = secret["refreshToken"].as_str().unwrap_or_default().to_string();
    if refresh.is_empty() {
        return Err(reauth(ApiError::new("This account is not signed in. Please sign in again.", "REAUTH")));
    }
    let provider = account["oauthProvider"].as_str().unwrap_or("microsoft");
    let scope = scope_for(provider, account["api"].as_str().unwrap_or_default());
    let client = client_for(app, provider)?;
    let t = token_with(
        provider,
        &client,
        &[("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("scope", scope)],
    )
    .await
    .map_err(|e| if e.code == "REAUTH" { reauth(e) } else { e })?;
    // Microsoft hands out a new refresh token now and then: keep it.
    if let Some(new_refresh) = t["refresh_token"].as_str().filter(|r| *r != refresh) {
        let stored = json!({ "refreshToken": new_refresh }).to_string();
        if let Ok(store) = app.state::<App>().store() {
            let _ = store.set_account_secret(&id, &stored);
        }
    }
    let access = t["access_token"].as_str().unwrap_or_default().to_string();
    let secs = t["expires_in"].as_u64().unwrap_or(3600).saturating_sub(60);
    TOKENS.lock().insert(id, (access.clone(), Instant::now() + Duration::from_secs(secs)));
    Ok(access)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_and_tokens() {
        assert!(valid_client("microsoft", "00000000-1111-2222-3333-444444444444"));
        assert!(!valid_client("microsoft", "nope"));
        assert!(valid_client("google", "123-abc.apps.googleusercontent.com"));
        assert!(!valid_client("google", "x.example.com"));
        let payload = B64URL.encode(br#"{"email":"Anna@Example.org"}"#);
        assert_eq!(email_from_id_token(&format!("h.{payload}.s")), "anna@example.org");
        let u = url::Url::parse("http://127.0.0.1:5/?code=abc&state=xyz").unwrap();
        assert_eq!(code_from_redirect(&u, "xyz").unwrap(), "abc");
        assert!(code_from_redirect(&u, "other").is_err());
    }
}
