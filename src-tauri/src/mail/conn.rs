//! A line-based connection to a mail server (SMTP, POP3, ManageSieve):
//! plain TCP that can be switched to TLS (STARTTLS / STLS), or TLS from the
//! start. Certificates are checked against the system's trust store (see
//! net.rs). Every read and write has a time limit, so a silent server
//! cannot hang the program.
//!
//! Also here: what the protocols share - the credentials of an account and
//! turning network errors into errors the window can explain.

use crate::error::{ApiError, ApiResult};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

/// Time limit of a single read or write.
const IO_TIMEOUT: Duration = Duration::from_secs(90);
/// Longest line a server may send.
const MAX_LINE: usize = 1024 * 1024;

enum Stream {
    Plain(BufReader<TcpStream>),
    Tls(Box<BufReader<TlsStream<TcpStream>>>),
    /// Only while switching to TLS.
    None,
}

/// The connection.
pub struct Conn {
    stream: Stream,
    host: String,
}

/// A network error as an error the window explains (see mail::explain).
pub fn io_error(e: std::io::Error, host: &str) -> ApiError {
    use std::io::ErrorKind::*;
    match e.kind() {
        TimedOut => ApiError::new(e.to_string(), "ETIMEDOUT"),
        ConnectionRefused | ConnectionReset | ConnectionAborted | NotConnected | BrokenPipe | UnexpectedEof
        | NetworkUnreachable | HostUnreachable | NetworkDown => {
            ApiError::new(format!("Cannot connect to the server ({e})."), "CONNECT").var("detail", e.to_string())
        }
        _ if e.to_string().contains("failed to lookup") || e.to_string().contains("Name or service not known") => {
            ApiError::new(format!("Server not found: {host}"), "SERVER_NOT_FOUND").var("host", host)
        }
        InvalidData => ApiError::new(format!("Secure connection failed: {e}"), "TLS").var("detail", e.to_string()),
        _ => ApiError::new(format!("Cannot connect to the server ({e})."), "CONNECT").var("detail", e.to_string()),
    }
}

/// Errors that mean "no connection" (as opposed to a refused login).
pub fn is_offline(e: &ApiError) -> bool {
    matches!(e.code.as_str(), "CONNECT" | "SERVER_NOT_FOUND" | "ETIMEDOUT" | "OFFLINE")
}

impl Conn {
    /// Connect; `tls` = TLS from the start (ports 465, 993, 995).
    pub async fn open(host: &str, port: u16, tls: bool) -> ApiResult<Self> {
        let host = host.trim().to_string();
        if host.is_empty() {
            return Err(ApiError::new("No server is set.", "SERVER_NOT_FOUND").var("host", ""));
        }
        let tcp = crate::net::tcp(&host, port).await.map_err(|e| io_error(e, &host))?;
        let stream = if tls {
            let s = crate::net::tls(tcp, &host).await.map_err(|e| io_error(e, &host))?;
            Stream::Tls(Box::new(BufReader::new(s)))
        } else {
            Stream::Plain(BufReader::new(tcp))
        };
        Ok(Self { stream, host })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn is_tls(&self) -> bool {
        matches!(self.stream, Stream::Tls(_))
    }

    /// Switch the connection to TLS (after STARTTLS / STLS was accepted).
    pub async fn start_tls(&mut self) -> ApiResult<()> {
        match std::mem::replace(&mut self.stream, Stream::None) {
            Stream::Plain(reader) => {
                let tcp = reader.into_inner();
                let s = crate::net::tls(tcp, &self.host).await.map_err(|e| io_error(e, &self.host))?;
                self.stream = Stream::Tls(Box::new(BufReader::new(s)));
                Ok(())
            }
            other => {
                self.stream = other;
                Ok(())
            }
        }
    }

    /// Send bytes as they are.
    pub async fn write(&mut self, data: &[u8]) -> ApiResult<()> {
        let host = self.host.clone();
        let fut = async {
            match &mut self.stream {
                Stream::Plain(s) => {
                    s.get_mut().write_all(data).await?;
                    s.get_mut().flush().await
                }
                Stream::Tls(s) => {
                    s.get_mut().write_all(data).await?;
                    s.get_mut().flush().await
                }
                Stream::None => Err(std::io::Error::from(std::io::ErrorKind::NotConnected)),
            }
        };
        tokio::time::timeout(IO_TIMEOUT, fut)
            .await
            .map_err(|_| ApiError::new("The server did not answer in time.", "ETIMEDOUT"))?
            .map_err(|e| io_error(e, &host))
    }

    /// Send a command line (CRLF added).
    pub async fn send_line(&mut self, line: &str) -> ApiResult<()> {
        self.write(format!("{line}\r\n").as_bytes()).await
    }

    /// Read one line (without CRLF), as raw bytes.
    pub async fn read_line_bytes(&mut self) -> ApiResult<Vec<u8>> {
        let host = self.host.clone();
        let mut buf = Vec::new();
        let fut = async {
            let n = match &mut self.stream {
                Stream::Plain(s) => (&mut *s).take(MAX_LINE as u64).read_until(b'\n', &mut buf).await?,
                Stream::Tls(s) => (&mut **s).take(MAX_LINE as u64).read_until(b'\n', &mut buf).await?,
                Stream::None => return Err(std::io::Error::from(std::io::ErrorKind::NotConnected)),
            };
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            Ok(())
        };
        tokio::time::timeout(IO_TIMEOUT, fut)
            .await
            .map_err(|_| ApiError::new("The server did not answer in time.", "ETIMEDOUT"))?
            .map_err(|e| io_error(e, &host))?;
        while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
            buf.pop();
        }
        Ok(buf)
    }

    /// Read one line as text.
    pub async fn read_line(&mut self) -> ApiResult<String> {
        Ok(String::from_utf8_lossy(&self.read_line_bytes().await?).into_owned())
    }
}

/// Credentials of an account for IMAP, POP3, SMTP and ManageSieve.
pub struct Auth {
    pub user: String,
    /// Password (password accounts).
    pub pass: String,
    /// Access token (accounts signed in with the browser).
    pub token: Option<String>,
}

impl Auth {
    /// The XOAUTH2 string (base64 is added by the caller where needed).
    pub fn xoauth2(&self) -> String {
        format!("user={}\x01auth=Bearer {}\x01\x01", self.user, self.token.as_deref().unwrap_or_default())
    }
}

/// Credentials for an account (`account` with decrypted secret). For
/// OAuth2 the user name must be the address the token was issued for.
pub async fn auth_for(app: &tauri::AppHandle, account: &serde_json::Value) -> ApiResult<Auth> {
    let user = account["username"]
        .as_str()
        .filter(|u| !u.is_empty())
        .or_else(|| account["email"].as_str())
        .unwrap_or_default()
        .to_string();
    if account["authType"] == "oauth2" {
        let token = crate::oauth::access_token(app, account).await?;
        return Ok(Auth { user, pass: String::new(), token: Some(token) });
    }
    Ok(Auth { user, pass: account["secret"].as_str().unwrap_or_default().to_string(), token: None })
}
