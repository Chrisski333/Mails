//! Reading messages: turns the source of a message (RFC 5322 / MIME) into
//! the parts the window shows - people, subject, date, text and HTML body,
//! attachments - and into the short summary of a message list.
//!
//! Parsing is done by `mail-parser`; this module only picks what the
//! program needs and gives it the shape the window expects:
//!
//! * addresses as `[{name, address}]`,
//! * `html` only when the message has an HTML version (otherwise "" and
//!   the window shows `text`); pictures inside the HTML (`cid:` links) are
//!   replaced by `data:` URLs, so the body needs nothing from outside,
//! * attachments without the pictures of the HTML body (`related`).

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mail_parser::{AddressList, Message, MessageParser, MessagePart, MessageRef, PartRole};
use serde_json::{Value, json};

/// A name and an address, as in From, To, Cc.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Addr {
    pub name: String,
    pub address: String,
}

impl Addr {
    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "address": self.address })
    }
}

pub fn addrs_json(list: &[Addr]) -> Value {
    Value::Array(list.iter().map(Addr::to_json).collect())
}

/// An attached file (or a picture of the HTML body).
#[derive(Debug, Clone, Default)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
    pub content_id: String,
    /// Part of the HTML body (picture shown in the text), not a file.
    pub related: bool,
    /// Content-Disposition: inline.
    pub inline: bool,
}

/// A parsed message with everything the program uses.
#[derive(Debug, Clone, Default)]
pub struct Parsed {
    pub subject: String,
    pub from: Vec<Addr>,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub reply_to: Vec<Addr>,
    /// ISO 8601 (UTC), or None when the message has no usable Date.
    pub date: Option<String>,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    /// HTML version ("" when the message has none).
    pub html: String,
    /// Plain-text version (made from the HTML when there is none).
    pub text: String,
    pub attachments: Vec<Attachment>,
    /// All header fields in order: (lower-case name, unfolded raw value).
    pub headers: Vec<(String, String)>,
    /// Size of the source in bytes.
    pub size: usize,
}

impl Parsed {
    /// First value of a header field (name in any case), decoded
    /// (encoded words) and unfolded.
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }

    /// All values of a header field.
    pub fn header_all(&self, name: &str) -> Vec<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().filter(|(n, _)| *n == name).map(|(_, v)| v.as_str()).collect()
    }

    /// First sender address, lower case.
    pub fn from_address(&self) -> String {
        self.from.first().map(|a| a.address.to_lowercase()).unwrap_or_default()
    }

    /// Date, or now when the message has none (as mailparser did).
    pub fn date_or_now(&self) -> String {
        self.date.clone().unwrap_or_else(now_iso)
    }

    /// Priority from the usual header fields: "high", "low" or "".
    pub fn priority(&self) -> &'static str {
        priority_of(|n| self.header(n).map(str::to_string))
    }

    /// Does the message carry files (not counting pictures of the body)?
    pub fn has_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.related)
    }

    /// Short summary for message lists (the same fields every backend gives).
    pub fn summary(&self) -> Value {
        json!({
            "subject": self.subject,
            "from": self.from.first().map(Addr::to_json).unwrap_or_else(|| json!({})),
            "to": addrs_json(&self.to),
            "date": self.date_or_now(),
            "size": self.size,
            "hasAttachments": self.has_attachments(),
            "priority": self.priority(),
            "messageId": self.message_id,
            "inReplyTo": self.in_reply_to,
        })
    }
}

/// The current time as ISO 8601 with milliseconds (like JavaScript).
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// A time in milliseconds as ISO 8601.
pub fn iso_from_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Milliseconds of an ISO 8601 / RFC 3339 time (0 when unreadable).
pub fn ms_from_iso(iso: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(iso).map(|d| d.timestamp_millis()).unwrap_or(0)
}

/// Priority of a message (see the old msginfo): X-Priority 1/2 high, 4/5
/// low; Importance, Priority and X-MSMail-Priority as words.
pub fn priority_of(get: impl Fn(&str) -> Option<String>) -> &'static str {
    let x = get("x-priority").unwrap_or_default();
    let digits: String = x.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    match digits.parse::<u32>() {
        Ok(1 | 2) => return "high",
        Ok(4 | 5) => return "low",
        _ => {}
    }
    let words: Vec<String> = ["importance", "priority", "x-msmail-priority"]
        .iter()
        .map(|n| get(n).unwrap_or_default().trim().to_lowercase())
        .collect();
    if words.iter().any(|w| w == "high" || w == "urgent") {
        "high"
    } else if words.iter().any(|w| w == "low" || w == "non-urgent") {
        "low"
    } else {
        ""
    }
}

fn addresses(list: Option<AddressList<'_>>) -> Vec<Addr> {
    let Some(list) = list else { return Vec::new() };
    list.mailboxes()
        .map(|m| Addr {
            name: m.name().unwrap_or_default().trim().to_string(),
            address: m.address().unwrap_or_default().trim().to_string(),
        })
        .filter(|a| !a.address.is_empty() || !a.name.is_empty())
        .collect()
}

/// Unfolded, decoded value of a header field (encoded words decoded).
fn header_value(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let unfolded: String = text.replace("\r\n", "\n").split('\n').map(str::trim_start).collect::<Vec<_>>().join(" ");
    decode_words(unfolded.trim())
}

/// Decode RFC 2047 encoded words ("=?utf-8?B?...?=") of a header value.
pub fn decode_words(value: &str) -> String {
    if !value.contains("=?") {
        return value.to_string();
    }
    // Let mail-parser do it: parse a tiny message with the value as subject.
    let fake = format!("Subject: {value}\r\n\r\n");
    MessageParser::new()
        .parse_headers(fake.as_bytes())
        .and_then(|m| m.subject().map(str::to_string))
        .unwrap_or_else(|| value.to_string())
}

/// Extension of a MIME type, for unnamed attachments.
fn extension_for(ctype: &str) -> &'static str {
    match ctype {
        "message/rfc822" => ".eml",
        "text/calendar" => ".ics",
        "text/plain" => ".txt",
        "text/html" => ".html",
        "application/pdf" => ".pdf",
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "text/vcard" | "text/x-vcard" => ".vcf",
        "application/pgp-keys" => ".asc",
        _ => "",
    }
}

fn mime_type(part: &MessagePart<'_>) -> String {
    part.content_type()
        .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")).to_lowercase())
        .unwrap_or_else(|| "text/plain".to_string())
}

fn trim_id(id: &str) -> String {
    id.trim().trim_start_matches('<').trim_end_matches('>').to_string()
}

/// Turn a message into [`Parsed`]. Never fails: damaged messages give what
/// can be read.
pub fn parse(raw: &[u8]) -> Parsed {
    match MessageParser::new().parse(raw) {
        Some(m) => from_message(&m, raw.len()),
        None => Parsed { size: raw.len(), text: String::from_utf8_lossy(raw).into_owned(), ..Default::default() },
    }
}

/// Only the header fields of a message (faster for lists).
pub fn parse_headers(raw: &[u8]) -> Parsed {
    match MessageParser::new().parse_headers(raw) {
        Some(m) => {
            let root = m.root();
            Parsed { size: raw.len(), ..header_fields(&root) }
        }
        None => Parsed { size: raw.len(), ..Default::default() },
    }
}

fn header_fields(root: &MessageRef<'_>) -> Parsed {
    let h = root.headers();
    let headers = h
        .iter()
        .map(|f| (f.raw_name().to_ascii_lowercase(), header_value(f.raw_value())))
        .collect();
    Parsed {
        subject: root.subject().unwrap_or_default().trim().to_string(),
        from: addresses(root.from()),
        to: addresses(root.to()),
        cc: addresses(root.cc()),
        bcc: addresses(root.bcc()),
        reply_to: addresses(root.reply_to()),
        date: root.date().map(|d| iso_from_ms(d.to_timestamp() * 1000)),
        message_id: root.message_id().map(trim_id).unwrap_or_default(),
        in_reply_to: root.in_reply_to().and_then(|l| l.first().map(trim_id)).unwrap_or_default(),
        references: root.references().map(|l| l.iter().map(trim_id).collect()).unwrap_or_default(),
        headers,
        ..Default::default()
    }
}

fn from_message(m: &Message<'_>, size: usize) -> Parsed {
    let root = m.root();
    let mut p = header_fields(&root);
    p.size = size;

    // HTML only when the message really has an HTML version.
    let has_html = root
        .html_body()
        .any(|part| part.is_content_type("text", "html") && matches!(part.role(), PartRole::HtmlBody | PartRole::CopiedBody));
    if has_html {
        let mut html = String::new();
        for part in root.html_body() {
            if part.is_content_type("text", "html") {
                html.push_str(&part.html_utf8().or_else(|| part.text()).unwrap_or_default());
            } else if part.is_text() {
                html.push_str(&mail_parser::text_to_html(&part.text().unwrap_or_default()));
            }
        }
        p.html = html;
    }
    let mut text = String::new();
    for part in root.text_body() {
        if part.is_content_type("text", "html") {
            text.push_str(&mail_parser::html_to_text(&part.text().unwrap_or_default()));
        } else if part.is_text() {
            text.push_str(&part.text().unwrap_or_default());
        }
    }
    if text.trim().is_empty() && !p.html.is_empty() {
        text = mail_parser::html_to_text(&p.html);
    }
    p.text = text;

    // Files: every leaf part outside the text and HTML versions.
    let mut n = 0;
    for part in root.parts() {
        if part.is_multipart() {
            continue;
        }
        let in_body = matches!(part.role(), PartRole::TextBody | PartRole::HtmlBody | PartRole::CopiedBody)
            || (part.is_text() && (part.in_text_body() || part.in_html_body()) && !part.is_attachment());
        if in_body && part.role() != PartRole::MediaBody {
            continue;
        }
        if part.role() == PartRole::Dropped && part.decoded_len() == 0 {
            continue;
        }
        n += 1;
        let ctype = mime_type(&part);
        let cid = part.content_id().map(trim_id).unwrap_or_default();
        let related = !cid.is_empty() && p.html.contains(&format!("cid:{cid}"));
        let filename = part
            .attachment_name()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| (ctype == "message/rfc822").then(|| part.nested().and_then(|n| n.subject().map(|s| format!("{s}.eml")))).flatten())
            .unwrap_or_else(|| format!("attachment-{n}{}", extension_for(&ctype)));
        let content = if part.is_message() { part.raw_body().to_vec() } else { part.decoded().into_owned() };
        p.attachments.push(Attachment {
            filename,
            content_type: ctype,
            content,
            content_id: cid,
            related,
            inline: part.is_inline(),
        });
    }

    // Pictures of the HTML body as data: URLs (as mailparser did).
    if !p.html.is_empty() {
        for a in p.attachments.iter().filter(|a| a.related) {
            let url = format!("data:{};base64,{}", a.content_type, B64.encode(&a.content));
            p.html = p.html.replace(&format!("cid:{}", a.content_id), &url);
        }
    }
    p
}

/// The header block of a message (up to the empty line).
pub fn header_block(raw: &[u8]) -> &[u8] {
    let max = raw.len().min(256 * 1024);
    let s = &raw[..max];
    for i in 0..s.len() {
        if s[i..].starts_with(b"\r\n\r\n") || s[i..].starts_with(b"\n\n") {
            return &s[..i];
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIL: &str = "From: \"Anna B.\" <anna@example.org>\r\nTo: bob@example.net, Carl <carl@example.net>\r\nSubject: =?utf-8?B?SGFsbG8gV2VsdA==?=\r\nDate: Mon, 21 Dec 2026 10:00:00 +0100\r\nMessage-ID: <abc@example.org>\r\nX-Priority: 1\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: multipart/related; boundary=\"b2\"\r\n\r\n--b2\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hi <img src=\"cid:pic1\"></p>\r\n--b2\r\nContent-Type: image/png\r\nContent-ID: <pic1>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--b2--\r\n--b1\r\nContent-Type: application/pdf; name=\"doc.pdf\"\r\nContent-Disposition: attachment; filename=\"doc.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n--b1--\r\n";

    #[test]
    fn parses_people_bodies_and_files() {
        let p = parse(MAIL.as_bytes());
        assert_eq!(p.subject, "Hallo Welt");
        assert_eq!(p.from[0], Addr { name: "Anna B.".into(), address: "anna@example.org".into() });
        assert_eq!(p.to.len(), 2);
        assert_eq!(p.message_id, "abc@example.org");
        assert_eq!(p.date.as_deref(), Some("2026-12-21T09:00:00.000Z"));
        assert_eq!(p.priority(), "high");
        assert!(p.html.contains("data:image/png;base64,"));
        assert!(p.text.contains("Hi"));
        let files: Vec<_> = p.attachments.iter().filter(|a| !a.related).collect();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "doc.pdf");
        assert_eq!(files[0].content, b"%PDF-");
        assert!(p.has_attachments());
    }

    #[test]
    fn plain_text_has_no_html() {
        let p = parse(b"Subject: x\r\n\r\nJust text\r\n");
        assert!(p.html.is_empty());
        assert!(p.text.starts_with("Just text"));
        assert_eq!(p.priority(), "");
    }
}
