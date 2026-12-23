//! A small ManageSieve client (RFC 5804): enough to read, store and
//! activate the filter script that holds the out-of-office reply.
//!
//! Only encrypted connections (STARTTLS) and SASL PLAIN are used; a server
//! on the own computer (loopback) may also be reached without TLS.

use crate::error::{ApiError, ApiResult};
use base64::Engine;
use std::collections::HashMap;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

pub const SIEVE_PORT: u16 = 4190;
const TIMEOUT: Duration = Duration::from_secs(20);

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

fn err(message: impl Into<String>, code: &str) -> ApiError {
    let m = message.into();
    ApiError::new(m.clone(), code).var("detail", m)
}

fn connect_err(message: impl Into<String>, host: &str, port: u16) -> ApiError {
    ApiError::new(message.into(), "SIEVE_CONNECT").var("host", format!("{host}:{port}"))
}

/// A server answer: the lines before the status line, and that line.
struct Response {
    ok: bool,
    text: String,
    lines: Vec<String>,
}

pub struct Sieve {
    io: BufReader<Pin<Box<dyn Stream>>>,
    pub extensions: Vec<String>,
}

/// Quote a string for a command.
pub fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A string as a literal ({n+} and the bytes).
fn literal(s: &str) -> String {
    format!("{{{}+}}\r\n{s}", s.len())
}

/// The text of a quoted string (or an atom).
pub fn unquote(s: &str) -> String {
    let s = s.trim();
    match s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => {
            let mut out = String::new();
            let mut it = inner.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    if let Some(n) = it.next() {
                        out.push(n);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
        None => s.to_string(),
    }
}

fn caps_of(lines: &[String], caps: &mut HashMap<String, String>) {
    let re = regex::Regex::new(r#"^"([^"]+)"(?:\s+"([^"]*)")?"#).expect("regex");
    for l in lines {
        if let Some(m) = re.captures(l) {
            caps.insert(m[1].to_uppercase(), m.get(2).map_or(String::new(), |v| v.as_str().to_string()));
        }
    }
}

async fn read_line<R: AsyncRead + Unpin>(io: &mut BufReader<R>) -> ApiResult<String> {
    let mut buf = Vec::new();
    let n = tokio::time::timeout(TIMEOUT, io.read_until(b'\n', &mut buf))
        .await
        .map_err(|_| err("No answer from the server.", "SIEVE_CONNECT"))?
        .map_err(|e| err(e.to_string(), "SIEVE_CONNECT"))?;
    if n == 0 {
        return Err(err("The connection was closed.", "SIEVE_CONNECT"));
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn read_response<R: AsyncRead + Unpin>(io: &mut BufReader<R>) -> ApiResult<Response> {
    let lit = regex::Regex::new(r"\{(\d+)\+?\}$").expect("regex");
    let status = regex::Regex::new(r"(?i)^(OK|NO|BYE)\b\s*(.*)$").expect("regex");
    let mut lines = Vec::new();
    loop {
        let mut line = read_line(io).await?;
        // Literals: {n} at the end of a line, then n bytes.
        while let Some(m) = lit.captures(&line.clone()) {
            let n: usize = m[1].parse().unwrap_or(0);
            if n > 10 * 1024 * 1024 {
                return Err(err("The answer is too large.", "SIEVE_ERROR"));
            }
            let mut data = vec![0u8; n];
            tokio::time::timeout(TIMEOUT, io.read_exact(&mut data))
                .await
                .map_err(|_| err("No answer from the server.", "SIEVE_CONNECT"))?
                .map_err(|e| err(e.to_string(), "SIEVE_CONNECT"))?;
            let start = m.get(0).expect("match").start();
            line.truncate(start);
            line.push_str(&quote(&String::from_utf8_lossy(&data)));
            line.push_str(&read_line(io).await?);
        }
        if let Some(m) = status.captures(&line) {
            return Ok(Response { ok: m[1].eq_ignore_ascii_case("OK"), text: m[2].to_string(), lines });
        }
        lines.push(line);
    }
}

impl Sieve {
    pub async fn connect(host: &str, port: u16, user: &str, pass: &str) -> ApiResult<Sieve> {
        let tcp = crate::net::tcp(host, port).await.map_err(|e| connect_err(e.to_string(), host, port))?;
        let mut plain = BufReader::new(tcp);
        let greeting = read_response(&mut plain).await?;
        if !greeting.ok {
            return Err(err(greeting.text, "SIEVE_ERROR"));
        }
        let mut caps = HashMap::new();
        caps_of(&greeting.lines, &mut caps);
        let loopback = ["127.0.0.1", "::1", "localhost"].contains(&host.to_lowercase().as_str());
        let mut io: BufReader<Pin<Box<dyn Stream>>> = if caps.contains_key("STARTTLS") {
            plain.get_mut().write_all(b"STARTTLS\r\n").await.map_err(|e| connect_err(e.to_string(), host, port))?;
            let r = read_response(&mut plain).await?;
            if !r.ok {
                return Err(err(r.text, "SIEVE_ERROR"));
            }
            let tls = crate::net::tls(plain.into_inner(), host).await.map_err(|e| connect_err(e.to_string(), host, port))?;
            let mut io = BufReader::new(Box::pin(tls) as Pin<Box<dyn Stream>>);
            // After STARTTLS the server sends its capabilities again.
            let again = read_response(&mut io).await?;
            caps.clear();
            caps_of(&again.lines, &mut caps);
            io
        } else if loopback {
            BufReader::new(Box::pin(plain.into_inner()) as Pin<Box<dyn Stream>>)
        } else {
            return Err(err("The server does not offer an encrypted connection (STARTTLS).", "SIEVE_NO_TLS"));
        };
        if !caps.get("SASL").is_some_and(|s| s.to_uppercase().split_whitespace().any(|m| m == "PLAIN")) {
            return Err(err("The server does not accept a password sign-in (SASL PLAIN).", "SIEVE_AUTH"));
        }
        let token = base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{pass}"));
        let mut s = Sieve { io: BufReader::new(Box::pin(tokio::io::empty()) as Pin<Box<dyn Stream>>), extensions: Vec::new() };
        std::mem::swap(&mut s.io, &mut io);
        let auth = s.send(&format!("AUTHENTICATE \"PLAIN\" {}", quote(&token))).await?;
        if !auth.ok {
            return Err(err(if auth.text.is_empty() { "Sign-in failed.".into() } else { auth.text }, "SIEVE_AUTH"));
        }
        caps_of(&auth.lines, &mut caps);
        s.extensions = caps.get("SIEVE").map(|v| v.to_lowercase().split_whitespace().map(str::to_string).collect()).unwrap_or_default();
        Ok(s)
    }

    async fn send(&mut self, command: &str) -> ApiResult<Response> {
        let w = self.io.get_mut();
        tokio::time::timeout(TIMEOUT, async {
            w.write_all(command.as_bytes()).await?;
            w.write_all(b"\r\n").await?;
            w.flush().await
        })
        .await
        .map_err(|_| err("No answer from the server.", "SIEVE_CONNECT"))?
        .map_err(|e| err(e.to_string(), "SIEVE_CONNECT"))?;
        read_response(&mut self.io).await
    }

    async fn ok(&mut self, command: &str) -> ApiResult<Response> {
        let r = self.send(command).await?;
        if !r.ok {
            return Err(err(if r.text.is_empty() { "The server refused the command.".into() } else { r.text }, "SIEVE_ERROR"));
        }
        Ok(r)
    }

    /// The scripts: (name, active).
    pub async fn list_scripts(&mut self) -> ApiResult<Vec<(String, bool)>> {
        let r = self.ok("LISTSCRIPTS").await?;
        let re = regex::Regex::new(r#"(?i)^("(?:[^"\\]|\\.)*"|\S+)(\s+ACTIVE)?"#).expect("regex");
        Ok(r.lines.iter().filter_map(|l| re.captures(l).map(|m| (unquote(&m[1]), m.get(2).is_some()))).collect())
    }

    pub async fn get_script(&mut self, name: &str) -> ApiResult<String> {
        let r = self.ok(&format!("GETSCRIPT {}", quote(name))).await?;
        Ok(unquote(&r.lines.join("\r\n")))
    }

    pub async fn put_script(&mut self, name: &str, text: &str) -> ApiResult<()> {
        self.ok(&format!("PUTSCRIPT {} {}", quote(name), literal(text))).await.map(|_| ())
    }

    pub async fn set_active(&mut self, name: &str) -> ApiResult<()> {
        self.ok(&format!("SETACTIVE {}", quote(name))).await.map(|_| ())
    }

    pub async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.io.get_mut().write_all(b"LOGOUT\r\n")).await;
        let _ = self.io.get_mut().shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn responses_with_literals() {
        let data = b"\"IMPLEMENTATION\" \"Test\"\r\n\"SASL\" \"PLAIN\"\r\n{5}\r\nab\"cd\r\nOK \"done\"\r\n";
        let mut io = BufReader::new(&data[..]);
        let r = read_response(&mut io).await.unwrap();
        assert!(r.ok);
        assert_eq!(r.lines.len(), 3);
        assert_eq!(unquote(&r.lines[2]), "ab\"cd");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
    }
}
