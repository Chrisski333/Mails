//! HTTP client shared by every part of the core (Gmail, Microsoft Graph,
//! JMAP, OAuth, CardDAV, WebDAV, autoconfig, updates, key lookups).
//!
//! TLS is done by rustls; certificates are checked against the operating
//! system's trust store (rustls-platform-verifier), so company root
//! certificates installed on the computer are honoured exactly as in the
//! browser. Requests carry a neutral User-Agent and no cookies.

use std::sync::LazyLock;
use std::time::Duration;

/// User-Agent of every request (no personal or system details).
pub const USER_AGENT: &str = concat!("AUTEVICO-Bureau-Mails/", env!("CARGO_PKG_VERSION"));

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| build(Duration::from_secs(60)));

/// Use the "ring" crypto provider for every TLS connection of the program
/// (it builds on every platform without extra tools).
#[allow(deprecated)] // ring lacks post-quantum key exchange; it builds everywhere
pub fn ensure_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn build(timeout: Duration) -> reqwest::Client {
    ensure_crypto();
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .timeout(timeout)
        .https_only(false)
        .redirect(reqwest::redirect::Policy::limited(10))
        .build()
        .expect("HTTP client")
}

/// The shared client (60 s per request).
pub fn client() -> reqwest::Client {
    CLIENT.clone()
}

/// A client for long transfers (uploads of large attachments, downloads).
pub fn long_client() -> reqwest::Client {
    static LONG: LazyLock<reqwest::Client> = LazyLock::new(|| build(Duration::from_secs(3600)));
    LONG.clone()
}

/* ------------------------------------------------------------------ */
/* TLS for mail protocols (IMAP, POP3, SMTP, ManageSieve)              */
/* ------------------------------------------------------------------ */

use std::sync::Arc;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// TLS settings: certificates checked against the system's trust store.
pub fn tls_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: LazyLock<Arc<rustls::ClientConfig>> = LazyLock::new(|| {
        use rustls_platform_verifier::ConfigVerifierExt;
        ensure_crypto();
        Arc::new(rustls::ClientConfig::with_platform_verifier().expect("TLS configuration"))
    });
    CONFIG.clone()
}

/// Open a TCP connection (20 s timeout).
pub async fn tcp(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let fut = TcpStream::connect((host, port));
    match tokio::time::timeout(Duration::from_secs(20), fut).await {
        Ok(r) => {
            let s = r?;
            let _ = s.set_nodelay(true);
            Ok(s)
        }
        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "connection timed out")),
    }
}

/// Wrap a connection in TLS for `host` (implicit TLS or after STARTTLS).
pub async fn tls<S>(stream: S, host: &str) -> std::io::Result<TlsStream<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid server name"))?;
    let fut = TlsConnector::from(tls_config()).connect(name, stream);
    tokio::time::timeout(Duration::from_secs(30), fut)
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "TLS handshake timed out"))?
}

/* ------------------------------------------------------------------ */
/* DNS (MX and SRV records for the account setup)                      */
/* ------------------------------------------------------------------ */

use hickory_resolver::TokioResolver;

fn resolver() -> Option<TokioResolver> {
    static R: LazyLock<Option<TokioResolver>> = LazyLock::new(|| {
        // The system's DNS servers; where they cannot be read (mobile),
        // Cloudflare's public resolver.
        let builder = TokioResolver::builder_tokio().ok().or_else(|| {
            use hickory_resolver::config::{CLOUDFLARE, ResolverConfig};
            use hickory_resolver::net::runtime::TokioRuntimeProvider;
            Some(TokioResolver::builder_with_config(ResolverConfig::udp_and_tcp(&CLOUDFLARE), TokioRuntimeProvider::default()))
        })?;
        builder.build().ok()
    });
    R.clone()
}

/// MX records of a domain: (preference, host), best first.
pub async fn mx(domain: &str) -> Vec<(u16, String)> {
    let Some(r) = resolver() else { return vec![] };
    let Ok(Ok(lookup)) = tokio::time::timeout(Duration::from_secs(8), r.mx_lookup(domain)).await else { return vec![] };
    let mut out: Vec<(u16, String)> = lookup
        .answers()
        .iter()
        .filter_map(|rec| match &rec.data {
            hickory_resolver::proto::rr::RData::MX(mx) => {
                Some((mx.preference, mx.exchange.to_utf8().trim_end_matches('.').to_lowercase()))
            }
            _ => None,
        })
        .collect();
    out.sort();
    out
}

/// SRV records: (priority, weight, port, host).
pub async fn srv(name: &str) -> Vec<(u16, u16, u16, String)> {
    let Some(r) = resolver() else { return vec![] };
    let Ok(Ok(lookup)) = tokio::time::timeout(Duration::from_secs(8), r.srv_lookup(name)).await else { return vec![] };
    lookup
        .answers()
        .iter()
        .filter_map(|rec| match &rec.data {
            hickory_resolver::proto::rr::RData::SRV(s) => {
                Some((s.priority, s.weight, s.port, s.target.to_utf8().trim_end_matches('.').to_lowercase()))
            }
            _ => None,
        })
        .collect()
}
