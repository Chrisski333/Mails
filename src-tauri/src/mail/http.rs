//! Requests to the mail APIs (Microsoft Graph, Gmail, JMAP) with the
//! account's access token.
//!
//! * 401: the token is renewed once and the request repeated.
//! * 429 / 503: the request is repeated once after the server's
//!   Retry-After (at most 30 s).
//! * Time limits catch hanging connections only: the server must start
//!   answering within a minute (plus time for a large upload).

use crate::error::{ApiError, ApiResult};
use serde_json::Value;
use std::time::Duration;
use tauri::AppHandle;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_MIN_RATE: u64 = 10 * 1024;

/// What is sent.
pub enum Body {
    None,
    Json(Value),
    /// Raw bytes with a content type.
    Bytes(&'static str, Vec<u8>),
}

/// The answer.
pub struct Reply {
    pub status: u16,
    pub bytes: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
}

/// Which API (for error texts and codes).
#[derive(Clone, Copy)]
pub enum Api {
    Graph,
    Gmail,
    Jmap,
}

impl Api {
    fn name(self) -> &'static str {
        match self {
            Api::Graph => "Microsoft Graph",
            Api::Gmail => "Gmail",
            Api::Jmap => "JMAP",
        }
    }
    fn code(self) -> &'static str {
        match self {
            Api::Graph => "GRAPH",
            Api::Gmail => "GMAIL",
            Api::Jmap => "JMAP",
        }
    }
}

/// The token of the account: an OAuth access token, or (JMAP) the API
/// token / password stored as secret.
async fn token(app: &AppHandle, account: &Value) -> ApiResult<String> {
    if account["authType"] == "oauth2" {
        crate::oauth::access_token(app, account).await
    } else {
        Ok(account["secret"].as_str().unwrap_or_default().to_string())
    }
}

/// Send a request; errors as [`ApiError`] the window can explain.
pub async fn call(app: &AppHandle, account: &Value, api: Api, method: reqwest::Method, url: &str, body: Body) -> ApiResult<Reply> {
    let (ctype, bytes) = match &body {
        Body::None => (None, None),
        Body::Json(v) => (Some("application/json"), Some(serde_json::to_vec(v)?)),
        Body::Bytes(t, b) => (Some(*t), Some(b.clone())),
    };
    let id = account["id"].as_str().unwrap_or_default().to_string();
    let limit = ANSWER_TIMEOUT + Duration::from_secs(bytes.as_ref().map_or(0, |b| b.len() as u64) / UPLOAD_MIN_RATE);
    for attempt in 0..2 {
        let tok = token(app, account).await?;
        let mut req = crate::net::long_client().request(method.clone(), url).bearer_auth(&tok).timeout(limit);
        if let (Some(t), Some(b)) = (ctype, &bytes) {
            req = req.header(reqwest::header::CONTENT_TYPE, t).body(b.clone());
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => return Err(ApiError::new("The server did not answer in time.", "ETIMEDOUT")),
            Err(e) => {
                let detail = e.to_string();
                return Err(ApiError::new(format!("Cannot connect to the server ({detail})."), "CONNECT").var("detail", detail));
            }
        };
        let status = res.status().as_u16();
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2)
            .min(30);
        let bytes_in = res.bytes().await.map_err(|e| ApiError::new(e.to_string(), "CONNECT"))?.to_vec();
        if status == 401 && attempt == 0 && account["authType"] == "oauth2" {
            crate::oauth::invalidate(&id);
            continue;
        }
        if (status == 429 || status == 503) && attempt == 0 {
            tokio::time::sleep(Duration::from_secs(retry_after)).await;
            continue;
        }
        if !(200..300).contains(&status) {
            let info: Value = serde_json::from_slice(&bytes_in).unwrap_or(Value::Null);
            let message = info["error"]["message"]
                .as_str()
                .or_else(|| info["error_description"].as_str())
                .or_else(|| info["detail"].as_str())
                .or_else(|| info["error"].as_str())
                .unwrap_or("request failed")
                .to_string();
            let code = match status {
                401 | 403 => "REAUTH",
                404 => "NOT_FOUND",
                429 | 503 => "THROTTLED",
                _ => api.code(),
            };
            return Err(ApiError::new(format!("{}: {message} ({status})", api.name()), code)
                .var("email", account["email"].as_str().unwrap_or_default())
                .var("detail", format!(" ({message})")));
        }
        return Ok(Reply { status, bytes: bytes_in });
    }
    Err(ApiError::new(format!("{}: request failed", api.name()), api.code()))
}

/// Percent-encode a path segment or query value.
pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20")
}
