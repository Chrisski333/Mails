//! Automatic account setup: find the servers of an unknown mail domain.
//!
//! Tried in this order (like Thunderbird):
//! 1. the domain's own autoconfig file and the MX records (in parallel) -
//!    a domain whose mail is hosted by Google, Microsoft, Apple or Fastmail
//!    gets that provider's preset;
//! 2. Thunderbird's provider database (ISPDB);
//! 3. Microsoft Autodiscover (Exchange servers) and DNS SRV records
//!    (RFC 6186 / RFC 8314, JMAP: RFC 8620);
//! 4. probing the usual names (imap./smtp./mail.<domain>).
//!
//! Only https is used for configuration files, and only servers reachable
//! with TLS (implicit or STARTTLS) are suggested. The result is a proposal
//! the user sees and can change before the account is saved.

use crate::error::ApiResult;
use regex::Regex;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BODY: usize = 512 * 1024;
const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/";

/// Domain of an address, "" when it is no plausible address.
pub fn domain_of(email: &str) -> String {
    let e = email.trim();
    let Some((local, domain)) = e.rsplit_once('@') else { return String::new() };
    if local.is_empty() || local.contains(char::is_whitespace) || local.contains('@') {
        return String::new();
    }
    let d = domain.to_lowercase();
    let d = d.trim_end_matches('.');
    let tld = d.rsplit('.').next().unwrap_or_default();
    let ok = d.contains('.')
        && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic());
    if ok { d.to_string() } else { String::new() }
}

/// A plausible host name (letters, digits, hyphens; at least one dot).
pub fn valid_host(h: &str) -> bool {
    if h.is_empty() || h.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = h.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let tld = labels[labels.len() - 1];
    if !(2..=63).contains(&tld.len()) || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    labels.iter().all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    })
}

/// GET or POST over https; the text, or None (error, http, too large).
async fn get_text(url: &str, post: Option<&str>) -> Option<String> {
    let client = crate::net::client();
    let req = match post {
        Some(body) => client.post(url).header("Content-Type", "text/xml; charset=utf-8").body(body.to_string()),
        None => client.get(url),
    };
    let res = tokio::time::timeout(TIMEOUT, req.timeout(TIMEOUT).send()).await.ok()?.ok()?;
    if !res.status().is_success() || res.url().scheme() != "https" {
        return None;
    }
    let text = res.text().await.ok()?;
    (text.len() <= MAX_BODY).then_some(text)
}

/// Text of the first element `name` (any namespace prefix), CDATA unwrapped.
fn tag(xml: &str, name: &str) -> String {
    let re = Regex::new(&format!(r"(?is)<(?:[\w-]+:)?{name}(?:\s[^>]*)?>(.*?)</(?:[\w-]+:)?{name}>")).expect("regex");
    re.captures(xml)
        .map(|c| {
            let inner = c.get(1).map_or("", |m| m.as_str());
            Regex::new(r"(?s)<!\[CDATA\[(.*?)\]\]>").expect("regex").replace_all(inner, "$1").trim().to_string()
        })
        .unwrap_or_default()
}

/// All elements `name`: (attributes, body).
fn tags(xml: &str, name: &str) -> Vec<(String, String)> {
    let re = Regex::new(&format!(r"(?is)<(?:[\w-]+:)?{name}(\s[^>]*)?>(.*?)</(?:[\w-]+:)?{name}>")).expect("regex");
    re.captures_iter(xml)
        .map(|c| (c.get(1).map_or("", |m| m.as_str()).to_string(), c.get(2).map_or("", |m| m.as_str()).to_string()))
        .collect()
}

fn attr(attrs: &str, name: &str) -> String {
    Regex::new(&format!(r#"(?i){name}\s*=\s*"([^"]*)""#))
        .expect("regex")
        .captures(attrs)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

/// Expand %EMAILADDRESS% and friends in a user name pattern.
fn user_name(pattern: &str, email: &str) -> String {
    let (local, domain) = email.split_once('@').unwrap_or((email, ""));
    let p = if pattern.is_empty() { "%EMAILADDRESS%" } else { pattern };
    p.replace("%EMAILADDRESS%", email).replace("%EMAILLOCALPART%", local).replace("%EMAILDOMAIN%", domain)
}

/// Read a Mozilla autoconfig file (config-v1.1.xml).
pub fn parse_autoconfig(xml: &str, email: &str) -> Option<Value> {
    if !xml.to_lowercase().contains("<clientconfig") {
        return None;
    }
    struct Server {
        kind: String,
        host: String,
        port: u16,
        secure: bool,
        username: String,
        oauth: bool,
    }
    let server = |(attrs, body): &(String, String)| -> Option<Server> {
        let socket = tag(body, "socketType").to_uppercase();
        let host = tag(body, "hostname").to_lowercase();
        let port: u16 = tag(body, "port").parse().ok().filter(|p| *p > 0)?;
        if !valid_host(&host) || !["SSL", "STARTTLS"].contains(&socket.as_str()) {
            return None;
        }
        let oauth = tags(body, "authentication").iter().any(|(_, b)| b.trim().eq_ignore_ascii_case("oauth2"));
        Some(Server { kind: attr(attrs, "type").to_lowercase(), host, port, secure: socket == "SSL", username: user_name(&tag(body, "username"), email), oauth })
    };
    let incoming: Vec<Server> = tags(xml, "incomingServer").iter().filter_map(server).collect();
    let outgoing: Vec<Server> = tags(xml, "outgoingServer").iter().filter_map(server).filter(|s| s.kind == "smtp").collect();
    let inc = incoming.iter().find(|s| s.kind == "imap").or_else(|| incoming.iter().find(|s| s.kind == "pop3"))?;
    let out = outgoing.first()?;
    Some(json!({
        "protocol": inc.kind,
        "incoming": { "host": inc.host, "port": inc.port, "secure": inc.secure },
        "smtp": { "host": out.host, "port": out.port, "secure": out.secure },
        "username": inc.username,
        "oauth": inc.oauth
    }))
}

fn with_source(mut v: Value, source: &str) -> Value {
    v["source"] = json!(source);
    v
}

async fn from_autoconfig(domain: &str, email: &str) -> Option<Value> {
    let enc: String = url::form_urlencoded::byte_serialize(email.as_bytes()).collect();
    let own = [
        format!("https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={enc}"),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
    ];
    for url in own {
        if let Some(r) = get_text(&url, None).await.and_then(|x| parse_autoconfig(&x, email)) {
            return Some(with_source(r, "autoconfig"));
        }
    }
    from_ispdb(domain, email).await
}

async fn from_ispdb(domain: &str, email: &str) -> Option<Value> {
    let enc: String = url::form_urlencoded::byte_serialize(domain.as_bytes()).collect();
    let r = parse_autoconfig(&get_text(&format!("{ISPDB}{enc}"), None).await?, email)?;
    Some(with_source(r, "ispdb"))
}

/// Mail servers of the big providers, recognised by the MX host.
fn hosted_by(mx: &str) -> Option<&'static str> {
    let ends = |suffix: &str| mx == suffix || mx.ends_with(&format!(".{suffix}"));
    if ends("google.com") || ends("googlemail.com") {
        Some("gmail")
    } else if mx.ends_with(".mail.protection.outlook.com") || ends("outlook.com") {
        Some("exchange")
    } else if ends("mail.icloud.com") {
        Some("icloud")
    } else if ends("messagingengine.com") {
        Some("fastmail")
    } else {
        None
    }
}

/// "mx1.mail.example.co.uk" → "example.co.uk".
pub fn base_domain(host: &str) -> String {
    let h = host.to_lowercase();
    let parts: Vec<&str> = h.trim_end_matches('.').split('.').collect();
    let n = parts.len();
    let two_part = n > 2
        && ["co", "com", "net", "org", "ac", "gov", "or", "ne"].contains(&parts[n - 2])
        && parts[n - 1].len() == 2;
    let take = if two_part { 3 } else { 2 };
    parts[n.saturating_sub(take)..].join(".")
}

async fn from_mx(domain: &str, email: &str) -> Option<Value> {
    let mx = crate::net::mx(domain).await;
    let best = mx.first()?.1.clone();
    if let Some(provider) = hosted_by(&best) {
        return Some(json!({ "provider": provider, "source": "mx", "mx": best }));
    }
    let base = base_domain(&best);
    if !base.is_empty() && base != domain {
        if let Some(mut r) = from_ispdb(&base, email).await {
            r["source"] = json!("mx");
            r["mx"] = json!(best);
            return Some(r);
        }
    }
    None
}

fn autodiscover_request(email: &str) -> String {
    let clean: String = email.chars().filter(|c| !"<>&\"'".contains(*c)).collect();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006">
  <Request>
    <EMailAddress>{clean}</EMailAddress>
    <AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema>
  </Request>
</Autodiscover>"#
    )
}

/// Read a Microsoft Autodiscover answer (POX).
pub fn parse_autodiscover(xml: &str, email: &str) -> Option<Value> {
    if !xml.to_lowercase().contains("<autodiscover") {
        return None;
    }
    let redirect = tag(xml, "RedirectAddr");
    if redirect.contains('@') {
        return Some(json!({ "redirect": redirect.trim() }));
    }
    struct P {
        kind: String,
        host: String,
        port: u16,
        ssl: bool,
        enc: String,
        login: String,
    }
    let protocols: Vec<P> = tags(xml, "Protocol")
        .iter()
        .map(|(_, b)| P {
            kind: tag(b, "Type").to_uppercase(),
            host: tag(b, "Server").to_lowercase(),
            port: tag(b, "Port").parse().unwrap_or(0),
            ssl: tag(b, "SSL").to_lowercase() != "off",
            enc: tag(b, "Encryption").to_lowercase(),
            login: tag(b, "LoginName"),
        })
        .collect();
    let usable = |p: &P| valid_host(&p.host) && p.port > 0 && (p.ssl || p.enc == "tls" || p.enc == "ssl");
    let secure = |p: &P| match p.enc.as_str() {
        "tls" => false,
        "ssl" => true,
        _ => [993, 995, 465].contains(&p.port),
    };
    let inc = protocols.iter().find(|p| p.kind == "IMAP" && usable(p)).or_else(|| protocols.iter().find(|p| p.kind == "POP3" && usable(p)));
    let out = protocols.iter().find(|p| p.kind == "SMTP" && usable(p));
    if let (Some(i), Some(o)) = (inc, out) {
        return Some(json!({
            "protocol": if i.kind == "IMAP" { "imap" } else { "pop3" },
            "incoming": { "host": i.host, "port": i.port, "secure": secure(i) },
            "smtp": { "host": o.host, "port": o.port, "secure": secure(o) },
            "username": if i.login.is_empty() { email.to_string() } else { i.login.clone() }
        }));
    }
    if protocols.iter().any(|p| p.kind == "EXCH" || p.kind == "EXPR") {
        return Some(json!({ "provider": "exchangeServer" }));
    }
    None
}

fn from_autodiscover<'a>(domain: &'a str, email: &'a str, depth: u8) -> std::pin::Pin<Box<dyn Future<Output = Option<Value>> + Send + 'a>> {
    Box::pin(async move {
        let mut urls =
            vec![format!("https://autodiscover.{domain}/autodiscover/autodiscover.xml"), format!("https://{domain}/autodiscover/autodiscover.xml")];
        let mut srv = crate::net::srv(&format!("_autodiscover._tcp.{domain}")).await;
        srv.sort_by_key(|s| s.0);
        for (_, _, port, host) in srv {
            if valid_host(&host) {
                let p = if port != 0 && port != 443 { format!(":{port}") } else { String::new() };
                urls.push(format!("https://{host}{p}/autodiscover/autodiscover.xml"));
            }
        }
        let body = autodiscover_request(email);
        for url in urls {
            let Some(r) = get_text(&url, Some(&body)).await.and_then(|x| parse_autodiscover(&x, email)) else { continue };
            if let Some(next_addr) = r["redirect"].as_str() {
                let next = domain_of(next_addr);
                if !next.is_empty() && depth < 2 {
                    let addr = next_addr.to_string();
                    return from_autodiscover(&next, &addr, depth + 1).await;
                }
                continue;
            }
            return Some(with_source(r, "autodiscover"));
        }
        None
    })
}

/// Best SRV target: (host, port).
async fn srv_best(name: &str) -> Option<(String, u16)> {
    let mut list: Vec<_> = crate::net::srv(name).await.into_iter().filter(|s| !s.3.is_empty() && s.3 != ".").collect();
    list.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let best = list.into_iter().next()?;
    (valid_host(&best.3) && best.2 > 0).then_some((best.3, best.2))
}

async fn from_srv(domain: &str, email: &str) -> Option<Value> {
    let names = ["_jmap._tcp", "_imaps._tcp", "_imap._tcp", "_pop3s._tcp", "_submissions._tcp", "_submission._tcp"];
    let futs = names.iter().map(|n| {
        let full = format!("{n}.{domain}");
        async move { srv_best(&full).await }
    });
    let r: Vec<Option<(String, u16)>> = futures_util::future::join_all(futs).await;
    let (jmap, imaps, imap, pop3s, subs, sub) = (&r[0], &r[1], &r[2], &r[3], &r[4], &r[5]);
    if let Some((h, p)) = jmap {
        return Some(json!({
            "protocol": "jmap", "provider": "jmap", "incoming": { "host": h, "port": p, "secure": true },
            "smtp": { "host": "", "port": 0, "secure": true }, "username": email, "source": "srv"
        }));
    }
    let out = subs.as_ref().map(|(h, p)| (h, p, true)).or_else(|| sub.as_ref().map(|(h, p)| (h, p, false)))?;
    let inc = imaps
        .as_ref()
        .map(|(h, p)| (h, p, true, "imap"))
        .or_else(|| imap.as_ref().map(|(h, p)| (h, p, false, "imap")))
        .or_else(|| pop3s.as_ref().map(|(h, p)| (h, p, true, "pop3")))?;
    Some(json!({
        "protocol": inc.3, "incoming": { "host": inc.0, "port": inc.1, "secure": inc.2 },
        "smtp": { "host": out.0, "port": out.1, "secure": out.2 }, "username": email, "source": "srv"
    }))
}

/// Does a server answer like an IMAP ("* OK") or SMTP ("220") server?
async fn probe(host: &str, port: u16, imap: bool) -> bool {
    let run = async {
        let tcp = crate::net::tcp(host, port).await.ok()?;
        let mut buf = vec![0u8; 512];
        let n = if [993, 465, 995].contains(&port) {
            let mut s = crate::net::tls(tcp, host).await.ok()?;
            s.read(&mut buf).await.ok()?
        } else {
            let mut s = tcp;
            let n = s.read(&mut buf).await.ok()?;
            let _ = s.shutdown().await;
            n
        };
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        Some(if imap { text.to_uppercase().starts_with("* OK") } else { text.starts_with("220 ") || text.starts_with("220-") })
    };
    tokio::time::timeout(TIMEOUT, run).await.ok().flatten().unwrap_or(false)
}

async fn from_guess(domain: &str, email: &str) -> Option<Value> {
    let mut inc = None;
    for host in [format!("imap.{domain}"), format!("mail.{domain}")] {
        if probe(&host, 993, true).await {
            inc = Some(host);
            break;
        }
    }
    let inc = inc?;
    for host in [format!("smtp.{domain}"), format!("mail.{domain}")] {
        for (port, secure) in [(465u16, true), (587u16, false)] {
            if probe(&host, port, false).await {
                return Some(json!({
                    "protocol": "imap", "incoming": { "host": inc, "port": 993, "secure": true },
                    "smtp": { "host": host, "port": port, "secure": secure }, "username": email, "source": "guess"
                }));
            }
        }
    }
    None
}

/// Find the servers for an address (null when nothing was found).
pub async fn discover(email: &str) -> ApiResult {
    let address = email.trim().to_string();
    let domain = domain_of(&address);
    if domain.is_empty() {
        return Ok(Value::Null);
    }
    let (own, mx) = tokio::join!(from_autoconfig(&domain, &address), from_mx(&domain, &address));
    if let Some(m) = mx.as_ref().filter(|m| m.get("provider").is_some()) {
        return Ok(m.clone());
    }
    if let Some(o) = own {
        return Ok(o);
    }
    if let Some(m) = mx {
        return Ok(m);
    }
    let (ad, sv) = tokio::join!(from_autodiscover(&domain, &address, 0), from_srv(&domain, &address));
    if let Some(a) = ad.as_ref().filter(|a| a.get("provider").is_none()) {
        return Ok(a.clone());
    }
    if let Some(s) = sv {
        return Ok(s);
    }
    if let Some(a) = ad {
        return Ok(a);
    }
    Ok(from_guess(&domain, &address).await.unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains() {
        assert_eq!(domain_of("Anna@Example.ORG"), "example.org");
        assert_eq!(domain_of("anna@localhost"), "");
        assert!(valid_host("imap.example.org"));
        assert!(!valid_host("-x.example.org"));
        assert_eq!(base_domain("mx1.mail.example.co.uk"), "example.co.uk");
        assert_eq!(base_domain("mx.example.de"), "example.de");
    }

    #[test]
    fn autoconfig_file() {
        let xml = r#"<clientConfig version="1.1"><emailProvider id="example.org">
          <incomingServer type="imap"><hostname>imap.example.org</hostname><port>993</port><socketType>SSL</socketType>
            <username>%EMAILLOCALPART%</username><authentication>password-cleartext</authentication></incomingServer>
          <outgoingServer type="smtp"><hostname>smtp.example.org</hostname><port>587</port><socketType>STARTTLS</socketType>
            <username>%EMAILADDRESS%</username></outgoingServer></emailProvider></clientConfig>"#;
        let r = parse_autoconfig(xml, "anna@example.org").unwrap();
        assert_eq!(r["protocol"], "imap");
        assert_eq!(r["incoming"]["port"], 993);
        assert_eq!(r["smtp"]["secure"], false);
        assert_eq!(r["username"], "anna");
    }

    #[test]
    fn autodiscover_answer() {
        let xml = r#"<Autodiscover><Response><Account><Protocol><Type>IMAP</Type><Server>mail.example.org</Server><Port>993</Port><SSL>on</SSL></Protocol>
          <Protocol><Type>SMTP</Type><Server>mail.example.org</Server><Port>587</Port><Encryption>TLS</Encryption></Protocol></Account></Response></Autodiscover>"#;
        let r = parse_autodiscover(xml, "a@example.org").unwrap();
        assert_eq!(r["incoming"]["secure"], true);
        assert_eq!(r["smtp"]["secure"], false);
        let red = parse_autodiscover("<Autodiscover><RedirectAddr>b@other.org</RedirectAddr></Autodiscover>", "a@x.org").unwrap();
        assert_eq!(red["redirect"], "b@other.org");
    }
}
