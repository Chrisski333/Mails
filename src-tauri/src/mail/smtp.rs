//! Sending through SMTP (IMAP and POP3 accounts).
//!
//! Port 465 uses TLS from the start; every other port must switch to TLS
//! with STARTTLS before anything else is sent (a server without STARTTLS
//! is refused, so no password ever travels in plain text). Sign-in with
//! XOAUTH2 (accounts signed in with the browser), PLAIN or LOGIN.

use super::conn::{Auth, Conn};
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;

/// An answer of the server: code and text lines.
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.join(" ")
    }
    fn ok(&self) -> bool {
        (200..400).contains(&self.code)
    }
}

/// An open SMTP session.
pub struct Smtp {
    conn: Conn,
    caps: Vec<String>,
}

async fn reply(conn: &mut Conn) -> ApiResult<Reply> {
    let mut lines = Vec::new();
    loop {
        let line = conn.read_line().await?;
        let code = line.get(..3).and_then(|c| c.parse::<u16>().ok()).unwrap_or(0);
        let more = line.as_bytes().get(3) == Some(&b'-');
        lines.push(line.get(4..).unwrap_or_default().to_string());
        if !more || lines.len() > 1000 {
            return Ok(Reply { code, lines });
        }
    }
}

fn smtp_error(r: &Reply, what: &str) -> ApiError {
    let text = format!("{} {}", r.code, r.text());
    if matches!(r.code, 534 | 535 | 530 | 454) && what == "AUTH" {
        return ApiError::new(text.clone(), "AUTH_FAILED").var("detail", text);
    }
    ApiError::new(format!("The outgoing server refused the message: {text}"), "SMTP").var("detail", text)
}

impl Smtp {
    async fn command(&mut self, line: &str) -> ApiResult<Reply> {
        self.conn.send_line(line).await?;
        reply(&mut self.conn).await
    }

    async fn ehlo(&mut self) -> ApiResult<()> {
        let mut r = self.command("EHLO [127.0.0.1]").await?;
        if !r.ok() {
            r = self.command("HELO [127.0.0.1]").await?;
            if !r.ok() {
                return Err(smtp_error(&r, "EHLO"));
            }
        }
        self.caps = r.lines.iter().skip(1).map(|l| l.to_ascii_uppercase()).collect();
        Ok(())
    }

    fn has(&self, cap: &str) -> bool {
        self.caps.iter().any(|c| c == cap || c.starts_with(&format!("{cap} ")))
    }

    fn auth_methods(&self) -> Vec<String> {
        self.caps
            .iter()
            .filter_map(|c| c.strip_prefix("AUTH ").or_else(|| c.strip_prefix("AUTH=")))
            .flat_map(|m| m.split_whitespace().map(str::to_string).collect::<Vec<_>>())
            .collect()
    }

    /// Connect to the account's outgoing server and sign in.
    pub async fn connect(account: &Value, auth: &Auth) -> ApiResult<Self> {
        let s = &account["smtp"];
        let host = s["host"].as_str().unwrap_or_default();
        let port = crate::json::num(&s["port"]).unwrap_or(587.0) as u16;
        let secure = crate::json::truthy(&s["secure"]);
        let mut conn = Conn::open(host, port, secure).await?;
        let greeting = reply(&mut conn).await?;
        if greeting.code != 220 {
            return Err(smtp_error(&greeting, "CONNECT"));
        }
        let mut smtp = Smtp { conn, caps: Vec::new() };
        smtp.ehlo().await?;
        if !smtp.conn.is_tls() {
            if !smtp.has("STARTTLS") {
                return Err(ApiError::new("The outgoing server offers no encryption (STARTTLS).", "CONNECT")
                    .var("detail", "STARTTLS"));
            }
            let r = smtp.command("STARTTLS").await?;
            if r.code != 220 {
                return Err(smtp_error(&r, "STARTTLS"));
            }
            smtp.conn.start_tls().await?;
            smtp.ehlo().await?;
        }
        smtp.login(auth).await?;
        Ok(smtp)
    }

    async fn login(&mut self, auth: &Auth) -> ApiResult<()> {
        let methods = self.auth_methods();
        if auth.token.is_some() {
            let r = self.command(&format!("AUTH XOAUTH2 {}", B64.encode(auth.xoauth2()))).await?;
            if r.code == 334 {
                // The server explains the failure in a base64 JSON; answer to end it.
                let r2 = self.command("").await?;
                return Err(smtp_error(&Reply { code: 535, lines: vec![r.text(), r2.text()] }, "AUTH"));
            }
            return if r.ok() { Ok(()) } else { Err(smtp_error(&r, "AUTH")) };
        }
        if methods.is_empty() && auth.pass.is_empty() {
            return Ok(()); // server without sign-in (local relay)
        }
        if methods.iter().any(|m| m == "PLAIN") || !methods.iter().any(|m| m == "LOGIN") {
            let token = B64.encode(format!("\0{}\0{}", auth.user, auth.pass));
            let r = self.command(&format!("AUTH PLAIN {token}")).await?;
            return if r.ok() { Ok(()) } else { Err(smtp_error(&r, "AUTH")) };
        }
        let r = self.command("AUTH LOGIN").await?;
        if r.code != 334 {
            return Err(smtp_error(&r, "AUTH"));
        }
        let r = self.command(&B64.encode(&auth.user)).await?;
        if r.code != 334 {
            return Err(smtp_error(&r, "AUTH"));
        }
        let r = self.command(&B64.encode(&auth.pass)).await?;
        if r.ok() { Ok(()) } else { Err(smtp_error(&r, "AUTH")) }
    }

    /// Send a finished source to the given recipients.
    pub async fn send(&mut self, from: &str, to: &[String], raw: &[u8]) -> ApiResult<()> {
        if to.is_empty() {
            return Err(ApiError::new("The message has no recipients.", "NO_RECIPIENTS"));
        }
        let mut params = String::new();
        if self.has("8BITMIME") {
            params.push_str(" BODY=8BITMIME");
        }
        let unicode = !from.is_ascii() || to.iter().any(|t| !t.is_ascii());
        if unicode && self.has("SMTPUTF8") {
            params.push_str(" SMTPUTF8");
        }
        if self.has("SIZE") {
            params.push_str(&format!(" SIZE={}", raw.len()));
        }
        let r = self.command(&format!("MAIL FROM:<{from}>{params}")).await?;
        if !r.ok() {
            return Err(smtp_error(&r, "MAIL"));
        }
        for rcpt in to {
            let r = self.command(&format!("RCPT TO:<{rcpt}>")).await?;
            if !r.ok() {
                return Err(smtp_error(&r, "RCPT").var("address", rcpt.as_str()));
            }
        }
        let r = self.command("DATA").await?;
        if r.code != 354 {
            return Err(smtp_error(&r, "DATA"));
        }
        self.conn.write(&dot_stuff(raw)).await?;
        let r = reply(&mut self.conn).await?;
        if !r.ok() {
            return Err(smtp_error(&r, "DATA"));
        }
        Ok(())
    }

    /// End the session politely.
    pub async fn quit(mut self) {
        let _ = self.command("QUIT").await;
    }
}

/// Lines starting with "." get a second one; CRLF line ends; final ".".
fn dot_stuff(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 50 + 8);
    let mut start = true;
    let mut prev = 0u8;
    for &b in raw {
        if start && b == b'.' {
            out.push(b'.');
        }
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        start = b == b'\n';
        prev = b;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

/// Send a message through the account's outgoing server.
pub async fn send(app: &tauri::AppHandle, account: &Value, from: &str, to: &[String], raw: &[u8]) -> ApiResult<()> {
    let auth = super::conn::auth_for(app, account).await?;
    let mut s = Smtp::connect(account, &auth).await?;
    s.send(from, to, raw).await?;
    s.quit().await;
    Ok(())
}

/// Check that the outgoing server accepts the credentials.
pub async fn verify(app: &tauri::AppHandle, account: &Value) -> ApiResult<()> {
    let auth = super::conn::auth_for(app, account).await?;
    Smtp::connect(account, &auth).await?.quit().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn dot_stuffing() {
        assert_eq!(super::dot_stuff(b"a\n.b\r\n..c"), b"a\r\n..b\r\n...c\r\n.\r\n");
    }
}
