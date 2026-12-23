//! The out-of-office reply, stored on the server so it answers even while
//! the program is closed:
//!
//! * IMAP accounts: a block in the active Sieve script (ManageSieve), marked
//!   by BEGIN/END comments so the user's other filters stay untouched;
//! * JMAP (Fastmail): VacationResponse;
//! * Gmail: settings.vacation of the Gmail API;
//! * Outlook / Microsoft 365: automaticRepliesSetting of Microsoft Graph.
//!
//! The form: { enabled, start, end (YYYY-MM-DD, optional), subject, message }.

use super::sieve::{self, Sieve};
use crate::error::{ApiError, ApiResult};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tauri::AppHandle;

const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic openid email";
const MICROSOFT_SCOPE: &str = "https://graph.microsoft.com/MailboxSettings.ReadWrite openid email";
pub const SCRIPT_NAME: &str = "mails";
const BEGIN: &str = "# BEGIN Mails vacation";
const END: &str = "# END Mails vacation";

/// How the reply is stored for this account ("" = not possible).
pub fn method_of(account: &Value) -> &'static str {
    let s = |k: &str| account[k].as_str().unwrap_or_default();
    if s("protocol") == "jmap" {
        "jmap"
    } else if s("provider") == "gmail" || s("oauthProvider") == "google" {
        "google"
    } else if ["outlook", "exchange"].contains(&s("provider")) || s("oauthProvider") == "microsoft" || s("api") == "graph" {
        "microsoft"
    } else if ["icloud", "exchangeServer"].contains(&s("provider")) || s("authType") == "oauth2" {
        ""
    } else {
        "sieve"
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn is_date(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() && s.len() == 10
}

/// The form, checked.
pub fn clean(v: &Value) -> ApiResult<Value> {
    let date = |k: &str| v[k].as_str().filter(|d| is_date(d)).unwrap_or_default().to_string();
    let subject: String = v["subject"].as_str().unwrap_or_default().replace(['\r', '\n'], " ").chars().take(200).collect();
    let message: String = v["message"].as_str().unwrap_or_default().replace("\r\n", "\n").replace('\r', "\n").chars().take(20000).collect();
    let out = json!({ "enabled": crate::json::truthy(&v["enabled"]), "start": date("start"), "end": date("end"), "subject": subject, "message": message });
    let (start, end) = (date("start"), date("end"));
    if !start.is_empty() && !end.is_empty() && end < start {
        return Err(ApiError::new("The end lies before the start.", "VACATION_DATES"));
    }
    if out["enabled"] == true && message.trim().is_empty() {
        return Err(ApiError::new("Please enter the text of the reply.", "VACATION_TEXT"));
    }
    Ok(out)
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_string()
}

fn text_to_html(t: &str) -> String {
    format!("<div>{}</div>", t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\n', "<br>"))
}

fn html_to_text(h: &str) -> String {
    let br = regex::Regex::new(r"(?i)<br\s*/?>").expect("regex");
    let close = regex::Regex::new(r"(?i)</(p|div)>").expect("regex");
    let tags = regex::Regex::new(r"<[^>]+>").expect("regex");
    let t = br.replace_all(h, "\n");
    let t = close.replace_all(&t, "\n");
    let t = tags.replace_all(&t, "");
    t.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&").trim().to_string()
}

/* ------------------------------------------------------------------ */
/* Sieve                                                               */
/* ------------------------------------------------------------------ */

/// The script block for the reply ("" when it is off).
pub fn sieve_block(v: &Value, addresses: &[String]) -> String {
    if v["enabled"] != true {
        return String::new();
    }
    let (start, end, subject, message) = (s(v, "start"), s(v, "end"), s(v, "subject"), s(v, "message"));
    let dated = !start.is_empty() || !end.is_empty();
    let mut tests = Vec::new();
    if !start.is_empty() {
        tests.push(format!("currentdate :value \"ge\" \"date\" {}", sieve::quote(&start)));
    }
    if !end.is_empty() {
        tests.push(format!("currentdate :value \"le\" \"date\" {}", sieve::quote(&end)));
    }
    let mut args = vec![":days 1".to_string()];
    if !subject.is_empty() {
        args.push(format!(":subject {}", sieve::quote(&subject)));
    }
    if !addresses.is_empty() {
        args.push(format!(":addresses [{}]", addresses.iter().map(|a| sieve::quote(a)).collect::<Vec<_>>().join(", ")));
    }
    let action = format!("vacation {} {};", args.join(" "), sieve::quote(&message));
    let meta = json!({ "start": start, "end": end, "subject": subject }).to_string();
    let mut req = vec!["\"vacation\""];
    if dated {
        req.extend(["\"date\"", "\"relational\""]);
    }
    let body = if dated { format!("if allof ({}) {{\n  {action}\n}}", tests.join(", ")) } else { action };
    [BEGIN.to_string(), format!("# {meta}"), format!("require [{}];", req.join(", ")), body, END.to_string(), String::new()].join("\n")
}

/// The script without the program's block.
pub fn without_block(script: &str) -> String {
    let Some(at) = script.find(BEGIN) else { return script.to_string() };
    let Some(rel) = script[at..].find(END) else { return script.to_string() };
    let after = &script[at + rel + END.len()..];
    let after = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n')).unwrap_or(after);
    format!("{}{after}", &script[..at])
}

/// Put the block into a script: after its comments and require lines.
pub fn insert_block(script: &str, block: &str) -> String {
    let rest = without_block(script);
    if block.is_empty() {
        return rest;
    }
    let head = regex::Regex::new(r#"^(?:\s+|#[^\n]*\n|/\*(?s:.*?)\*/|require\s+(?:\[[^\]]*\]|"(?:[^"\\]|\\.)*")\s*;)*"#).expect("regex");
    let at = head.find(&rest).map_or(0, |m| m.end());
    let before = &rest[..at];
    let nl = if !before.is_empty() && !before.ends_with('\n') { "\n" } else { "" };
    format!("{before}{nl}{block}{}", &rest[at..])
}

/// The reply as the form shows it, read from a script.
pub fn parse_block(script: &str) -> Option<Value> {
    let at = script.find(BEGIN)?;
    let part = &script[at..at + script[at..].find(END).unwrap_or(script.len() - at)];
    let meta: Value = regex::Regex::new(r"(?m)^#\s*(\{.*\})\s*$")
        .expect("regex")
        .captures(part)
        .and_then(|m| serde_json::from_str(&m[1]).ok())
        .unwrap_or(json!({}));
    let from = part.find("vacation ").unwrap_or(0);
    let strings: Vec<String> = regex::Regex::new(r#""((?:[^"\\]|\\.)*)""#).expect("regex").captures_iter(&part[from..]).map(|m| sieve::unquote(&m[0])).collect();
    Some(json!({ "enabled": true, "start": s(&meta, "start"), "end": s(&meta, "end"), "subject": s(&meta, "subject"), "message": strings.last().cloned().unwrap_or_default() }))
}

fn sieve_server(account: &Value, over: &Value) -> ApiResult<(String, u16, String, String)> {
    let host = [&over["host"], &account["sieve"]["host"], &account["incoming"]["host"]]
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .find(|h| !h.is_empty())
        .unwrap_or_default()
        .to_string();
    let port = over["port"].as_u64().or_else(|| over["port"].as_str().and_then(|p| p.parse().ok())).or(account["sieve"]["port"].as_u64()).filter(|p| *p > 0 && *p < 65536).unwrap_or(sieve::SIEVE_PORT as u64) as u16;
    if host.is_empty() {
        return Err(ApiError::new("No server is known.", "SIEVE_CONNECT").var("host", "?"));
    }
    let user = account["username"].as_str().filter(|u| !u.is_empty()).or(account["email"].as_str()).unwrap_or_default().to_string();
    Ok((host, port, user, s(account, "secret")))
}

fn empty() -> Value {
    json!({ "enabled": false, "start": "", "end": "", "subject": "", "message": "" })
}

async fn sieve_get(account: &Value, over: &Value) -> ApiResult<Value> {
    let (host, port, user, pass) = sieve_server(account, over)?;
    let mut c = Sieve::connect(&host, port, &user, &pass).await?;
    let result = async {
        let active = c.list_scripts().await?.into_iter().find(|(_, a)| *a);
        match active {
            None => Ok(empty()),
            Some((name, _)) => Ok(parse_block(&c.get_script(&name).await?).unwrap_or_else(empty)),
        }
    }
    .await;
    c.close().await;
    result
}

async fn sieve_set(account: &Value, v: &Value, addresses: &[String], over: &Value) -> ApiResult<()> {
    let (host, port, user, pass) = sieve_server(account, over)?;
    let mut c = Sieve::connect(&host, port, &user, &pass).await?;
    let result = async {
        let mut need = Vec::new();
        if v["enabled"] == true {
            need.push("vacation");
            if v["start"] != "" || v["end"] != "" {
                need.extend(["date", "relational"]);
            }
        }
        let missing: Vec<&str> = need.into_iter().filter(|x| !c.extensions.iter().any(|e| e == x)).collect();
        if !missing.is_empty() {
            return Err(ApiError::new(format!("The server does not support: {}", missing.join(", ")), "SIEVE_UNSUPPORTED").var("detail", missing.join(", ")));
        }
        let block = sieve_block(v, addresses);
        match c.list_scripts().await?.into_iter().find(|(_, a)| *a) {
            Some((name, _)) => {
                let script = c.get_script(&name).await?;
                let next = insert_block(&script, &block);
                if next != script {
                    c.put_script(&name, &next).await?;
                }
            }
            None if !block.is_empty() => {
                c.put_script(SCRIPT_NAME, &block).await?;
                c.set_active(SCRIPT_NAME).await?;
            }
            None => {}
        }
        Ok(())
    }
    .await;
    c.close().await;
    result
}

/* ------------------------------------------------------------------ */
/* Gmail and Microsoft                                                 */
/* ------------------------------------------------------------------ */

async fn call(method: reqwest::Method, url: &str, token: &str, body: Option<Value>) -> ApiResult<Value> {
    let mut rb = crate::net::client().request(method, url).bearer_auth(token).timeout(Duration::from_secs(30));
    if let Some(b) = body {
        rb = rb.json(&b);
    }
    let res = rb.send().await.map_err(|e| ApiError::new(e.to_string(), "VACATION_FAILED").var("detail", e.to_string()))?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let detail = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"]["message"].as_str().map(str::to_string)).unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
        return Err(ApiError::new(detail.clone(), "VACATION_FAILED").var("detail", detail));
    }
    Ok(serde_json::from_str(&text).unwrap_or(json!({})))
}

const GMAIL_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me/settings/vacation";
const GRAPH_URL: &str = "https://graph.microsoft.com/v1.0/me/mailboxSettings";

/// Local midnight of a day in ms (end of day: the last millisecond).
fn day_ms(d: &str, end_of_day: bool) -> i64 {
    use chrono::TimeZone;
    let Ok(date) = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d") else { return 0 };
    let date = if end_of_day { date.succ_opt().unwrap_or(date) } else { date };
    let ms = chrono::Local.from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("time")).earliest().map_or(0, |t| t.timestamp_millis());
    if end_of_day { ms - 1 } else { ms }
}

fn ms_day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()).unwrap_or_default()
}

async fn google_get(token: &str) -> ApiResult<Value> {
    let v = call(reqwest::Method::GET, GMAIL_URL, token, None).await?;
    let time = |k: &str| v[k].as_str().and_then(|t| t.parse::<i64>().ok()).map(ms_day).unwrap_or_default();
    let plain = s(&v, "responseBodyPlainText");
    Ok(json!({
        "enabled": crate::json::truthy(&v["enableAutoReply"]), "start": time("startTime"), "end": time("endTime"),
        "subject": s(&v, "responseSubject"), "message": if plain.is_empty() { html_to_text(&s(&v, "responseBodyHtml")) } else { plain },
    }))
}

async fn google_set(token: &str, v: &Value) -> ApiResult<()> {
    let mut body = json!({ "enableAutoReply": v["enabled"], "responseSubject": v["subject"], "responseBodyPlainText": v["message"], "restrictToContacts": false, "restrictToDomain": false });
    if v["start"] != "" {
        body["startTime"] = json!(day_ms(&s(v, "start"), false).to_string());
    }
    if v["end"] != "" {
        body["endTime"] = json!(day_ms(&s(v, "end"), true).to_string());
    }
    call(reqwest::Method::PUT, GMAIL_URL, token, Some(body)).await.map(|_| ())
}

fn time_zone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into())
}

async fn microsoft_get(token: &str) -> ApiResult<Value> {
    let r = call(reqwest::Method::GET, &format!("{GRAPH_URL}?$select=automaticRepliesSetting"), token, None).await?;
    let st = &r["automaticRepliesSetting"];
    let scheduled = st["status"] == "scheduled";
    let day = |k: &str| if scheduled { st[k]["dateTime"].as_str().unwrap_or_default().chars().take(10).collect() } else { String::new() };
    let ext = s(st, "externalReplyMessage");
    Ok(json!({
        "enabled": st["status"] == "alwaysEnabled" || scheduled, "start": day("scheduledStartDateTime"), "end": day("scheduledEndDateTime"),
        "subject": "", "message": html_to_text(if ext.is_empty() { st["internalReplyMessage"].as_str().unwrap_or_default() } else { &ext }),
    }))
}

async fn microsoft_set(token: &str, v: &Value) -> ApiResult<()> {
    let enabled = v["enabled"] == true;
    let dated = enabled && (v["start"] != "" || v["end"] != "");
    let html = text_to_html(&s(v, "message"));
    let mut setting = json!({ "status": if !enabled { "disabled" } else if dated { "scheduled" } else { "alwaysEnabled" }, "externalAudience": "all", "internalReplyMessage": html, "externalReplyMessage": html });
    if dated {
        let start = Some(s(v, "start")).filter(|x| !x.is_empty()).unwrap_or_else(today);
        // Without an end: one year (Microsoft needs one).
        let end = Some(s(v, "end")).filter(|x| !x.is_empty()).unwrap_or_else(|| format!("{}{}", start[..4].parse::<i32>().unwrap_or(2000) + 1, &start[4..]));
        setting["scheduledStartDateTime"] = json!({ "dateTime": format!("{start}T00:00:00"), "timeZone": time_zone() });
        setting["scheduledEndDateTime"] = json!({ "dateTime": format!("{end}T23:59:59"), "timeZone": time_zone() });
    }
    call(reqwest::Method::PATCH, GRAPH_URL, token, Some(json!({ "automaticRepliesSetting": setting }))).await.map(|_| ())
}

/* ------------------------------------------------------------------ */
/* Entry points                                                        */
/* ------------------------------------------------------------------ */

/// Access tokens with the settings permission (memory only, 10 minutes).
static TOKENS: Mutex<Option<HashMap<String, (String, Instant)>>> = Mutex::new(None);

async fn token_for(app: &AppHandle, account: &Value, provider: &str) -> ApiResult<String> {
    let id = s(account, "id");
    let key = format!("{id}:{provider}");
    if let Some((t, until)) = TOKENS.lock().as_ref().and_then(|m| m.get(&key).cloned()) {
        if until > Instant::now() {
            return Ok(t);
        }
    }
    let scope = if provider == "google" { GOOGLE_SCOPE } else { MICROSOFT_SCOPE };
    let t = crate::oauth::sign_in(app, provider, &s(account, "email"), "", Some(scope)).await?;
    TOKENS.lock().get_or_insert_with(HashMap::new).insert(key, (t.access_token.clone(), Instant::now() + Duration::from_secs(600)));
    Ok(t.access_token)
}

fn unsupported() -> ApiError {
    ApiError::new("This account cannot store an out-of-office reply on its server.", "VACATION_UNSUPPORTED")
}

pub async fn get(app: &AppHandle, account: &Value, server: &Value) -> ApiResult<Value> {
    let method = method_of(account);
    let mut out = match method {
        "" => return Err(unsupported()),
        "jmap" => super::jmap::vacation_get(account).await?,
        "sieve" => {
            let (host, port, ..) = sieve_server(account, server)?;
            let mut v = sieve_get(account, server).await?;
            v["server"] = json!({ "host": host, "port": port });
            v
        }
        "google" => google_get(&token_for(app, account, "google").await?).await?,
        _ => microsoft_get(&token_for(app, account, "microsoft").await?).await?,
    };
    out["method"] = json!(method);
    Ok(out)
}

pub async fn set(app: &AppHandle, account: &Value, form: &Value, server: &Value) -> ApiResult<()> {
    let v = clean(form)?;
    match method_of(account) {
        "" => Err(unsupported()),
        "jmap" => super::jmap::vacation_set(account, &v).await,
        "sieve" => {
            let addresses: Vec<String> = super::compose::identities_of(account).into_iter().map(|(_, _, email)| email).filter(|e| !e.is_empty()).collect();
            sieve_set(account, &v, &addresses, server).await
        }
        "google" => google_set(&token_for(app, account, "google").await?, &v).await,
        _ => microsoft_set(&token_for(app, account, "microsoft").await?, &v).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sieve_blocks() {
        let v = clean(&json!({ "enabled": true, "start": "2026-07-01", "end": "2026-07-14", "subject": "Urlaub", "message": "Ich bin \"weg\".\nGrüße" })).unwrap();
        let block = sieve_block(&v, &["a@example.org".into()]);
        let script = "require [\"fileinto\"];\n# mine\nif header :contains \"subject\" \"x\" { fileinto \"X\"; }\n";
        let with = insert_block(script, &block);
        assert!(with.starts_with("require [\"fileinto\"];\n# mine\n# BEGIN Mails vacation"));
        assert!(with.ends_with("fileinto \"X\"; }\n"));
        let back = parse_block(&with).unwrap();
        assert_eq!(back["message"], "Ich bin \"weg\".\nGrüße");
        assert_eq!(back["start"], "2026-07-01");
        assert_eq!(without_block(&with), script);
        assert!(clean(&json!({ "enabled": true, "start": "2026-07-02", "end": "2026-07-01", "message": "x" })).is_err());
        assert_eq!(method_of(&json!({ "provider": "gmail" })), "google");
        assert_eq!(method_of(&json!({ "protocol": "imap", "provider": "other" })), "sieve");
    }
}
