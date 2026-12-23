//! A small POP3 client (RFC 1939): enough to download new messages.
//! TLS from the start (port 995) or STLS; sign-in with USER/PASS or, for
//! accounts signed in with the browser, AUTH XOAUTH2.

use super::conn::{Auth, Conn};
use crate::error::{ApiError, ApiResult};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;

/// An open POP3 session.
pub struct Pop3 {
    conn: Conn,
}

fn pop_error(line: &str) -> ApiError {
    let text = line.trim_start_matches("-ERR").trim().to_string();
    ApiError::new(if text.is_empty() { "POP3 error".into() } else { text.clone() }, "POP3").var("detail", text)
}

impl Pop3 {
    async fn status(&mut self) -> ApiResult<String> {
        let line = self.conn.read_line().await?;
        if line.starts_with("+OK") || line.starts_with('+') {
            Ok(line)
        } else {
            Err(pop_error(&line))
        }
    }

    async fn command(&mut self, cmd: &str) -> ApiResult<String> {
        self.conn.send_line(cmd).await?;
        self.status().await
    }

    /// A multi-line answer (raw bytes, dot-unstuffed, CRLF kept).
    async fn multiline(&mut self, cmd: &str) -> ApiResult<Vec<u8>> {
        self.command(cmd).await?;
        let mut out = Vec::new();
        loop {
            let line = self.conn.read_line_bytes().await?;
            if line == b"." {
                return Ok(out);
            }
            let body = if line.starts_with(b"..") { &line[1..] } else { &line[..] };
            out.extend_from_slice(body);
            out.extend_from_slice(b"\r\n");
            if out.len() > 512 * 1024 * 1024 {
                return Err(ApiError::msg("Message too large"));
            }
        }
    }

    /// Connect to the account's incoming server and sign in.
    pub async fn connect(account: &Value, auth: &Auth) -> ApiResult<Self> {
        let s = &account["incoming"];
        let host = s["host"].as_str().unwrap_or_default();
        let port = crate::json::num(&s["port"]).unwrap_or(995.0) as u16;
        let secure = crate::json::truthy(&s["secure"]);
        let mut pop = Pop3 { conn: Conn::open(host, port, secure).await? };
        pop.status().await?;
        if !pop.conn.is_tls() {
            // Encryption whenever the server offers it.
            if pop.command("STLS").await.is_ok() {
                pop.conn.start_tls().await?;
            }
        }
        if auth.token.is_some() {
            pop.conn.send_line("AUTH XOAUTH2").await?;
            let line = pop.conn.read_line().await?;
            if !line.starts_with('+') {
                return Err(ApiError::new(line.clone(), "AUTH_FAILED").var("detail", line));
            }
            pop.command(&B64.encode(auth.xoauth2()))
                .await
                .map_err(|e| ApiError::new(e.message.clone(), "AUTH_FAILED").var("detail", e.message))?;
        } else {
            let login = async {
                pop.command(&format!("USER {}", auth.user)).await?;
                pop.command(&format!("PASS {}", auth.pass)).await
            };
            login.await.map_err(|e| ApiError::new(e.message.clone(), "AUTH_FAILED").var("detail", e.message))?;
        }
        Ok(pop)
    }

    /// Messages on the server: (number, unique id).
    pub async fn uidl(&mut self) -> ApiResult<Vec<(u32, String)>> {
        let body = self.multiline("UIDL").await?;
        Ok(String::from_utf8_lossy(&body)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                Some((it.next()?.parse().ok()?, it.next()?.to_string()))
            })
            .collect())
    }

    /// Download one message.
    pub async fn retr(&mut self, num: u32) -> ApiResult<Vec<u8>> {
        self.multiline(&format!("RETR {num}")).await
    }

    /// Mark a message for deletion (done at QUIT).
    pub async fn dele(&mut self, num: u32) -> ApiResult<()> {
        self.command(&format!("DELE {num}")).await.map(|_| ())
    }

    pub async fn quit(mut self) {
        let _ = self.command("QUIT").await;
    }
}
