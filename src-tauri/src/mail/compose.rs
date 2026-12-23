//! Writing messages: turns what the composer sends (`mail:send`,
//! `mail:saveDraft`) into a MIME source.
//!
//! * The sender is always one of the account's own identities: the window
//!   cannot make the program send from any address it likes.
//! * Attachments are read from files the user chose or dropped (or that
//!   the program wrote to its temporary folder); other paths are refused.
//! * Pictures pasted into the HTML text arrive as `data:` URLs; most mail
//!   programs do not show those, so they are sent as inline parts the HTML
//!   refers to by Content-ID.

use super::mime::Addr;
use crate::error::{ApiError, ApiResult};
use crate::state::App;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::raw::Raw;
use mail_builder::headers::text::Text;
use serde_json::Value;
use std::path::Path;

/// Largest single inline picture that is embedded (larger ones are dropped).
const MAX_INLINE_IMAGE: usize = 15 * 1024 * 1024;

/// A file that goes with the message.
#[derive(Debug, Clone)]
pub struct Part {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
    /// Set for pictures of the HTML text (inline, referred to by cid:).
    pub cid: Option<String>,
}

/// A message to be compiled.
#[derive(Debug, Clone, Default)]
pub struct Outgoing {
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub subject: String,
    pub text: String,
    pub html: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    pub message_id: String,
    pub attachments: Vec<Part>,
    /// Extra header fields (name, value already encoded where needed).
    pub headers: Vec<(String, String)>,
    /// "high", "low" or "".
    pub priority: String,
}

impl Outgoing {
    /// Everybody who gets the message (To, Cc, Bcc).
    pub fn recipients(&self) -> Vec<Addr> {
        self.to.iter().chain(&self.cc).chain(&self.bcc).cloned().collect()
    }
}

/// Sender identities of an account: its own address first, then the
/// aliases of the account settings. Each: {id, name, email, signature}.
pub fn identities_of(account: &Value) -> Vec<(String, String, String)> {
    let name = account["name"].as_str().unwrap_or_default().to_string();
    let mut out = vec![(String::new(), name.clone(), account["email"].as_str().unwrap_or_default().to_string())];
    for i in account["identities"].as_array().into_iter().flatten() {
        let email = i["email"].as_str().unwrap_or_default();
        if email.is_empty() {
            continue;
        }
        let iname = i["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(&name);
        out.push((i["id"].as_str().unwrap_or_default().to_string(), iname.to_string(), email.to_string()));
    }
    out
}

/// The identity a message is sent from (unknown ids: the account's own).
pub fn identity_of(account: &Value, id: &str) -> Addr {
    let list = identities_of(account);
    let (_, name, email) = list.iter().find(|(i, _, _)| i == id).unwrap_or(&list[0]).clone();
    Addr { name, address: email }
}

/// Parse an address field as typed: "a@b.c, Name <d@e.f>; \"Last, First\" <g@h.i>".
pub fn parse_addresses(input: &str) -> Vec<Addr> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut angle = false;
    let mut items = Vec::new();
    for c in input.chars() {
        match c {
            '"' if !angle => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted => {
                angle = true;
                cur.push(c);
            }
            '>' if !quoted => {
                angle = false;
                cur.push(c);
            }
            ',' | ';' | '\n' if !quoted && !angle => items.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    items.push(cur);
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        // A group "Team: a@b, c@d;" was split already; drop its label.
        let item = match (item.find(':'), item.find('<'), item.find('@')) {
            (Some(colon), None, Some(at)) if colon < at && !item.starts_with('"') => item[colon + 1..].trim(),
            _ => item,
        };
        if let (Some(lt), Some(gt)) = (item.rfind('<'), item.rfind('>')) {
            if lt < gt {
                let name = item[..lt].trim().trim_matches('"').trim().to_string();
                let address = item[lt + 1..gt].trim().to_string();
                if !address.is_empty() {
                    out.push(Addr { name, address });
                }
                continue;
            }
        }
        let address = item.trim_matches(|c| c == '<' || c == '>' || c == '"').trim().to_string();
        if !address.is_empty() {
            out.push(Addr { name: String::new(), address });
        }
    }
    out
}

/// Addresses of a field: a typed string or a list of {name, address}.
pub fn addresses_of(v: &Value) -> Vec<Addr> {
    match v {
        Value::String(s) => parse_addresses(s),
        Value::Array(list) => list
            .iter()
            .flat_map(|x| match x {
                Value::String(s) => parse_addresses(s),
                Value::Object(_) => {
                    let address = x["address"].as_str().unwrap_or_default().trim().to_string();
                    if address.is_empty() {
                        Vec::new()
                    } else {
                        vec![Addr { name: x["name"].as_str().unwrap_or_default().trim().to_string(), address }]
                    }
                }
                _ => Vec::new(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// MIME type of a file name.
pub fn mime_for(name: &str) -> &'static str {
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "txt" | "log" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "ics" => "text/calendar",
        "vcf" => "text/vcard",
        "eml" => "message/rfc822",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "json" => "application/json",
        "xml" => "application/xml",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "odp" => "application/vnd.oasis.opendocument.presentation",
        "rtf" => "application/rtf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "asc" => "application/pgp-keys",
        "p7s" => "application/pkcs7-signature",
        "cer" | "crt" => "application/pkix-cert",
        _ => "application/octet-stream",
    }
}

/// Replace `data:` pictures of the HTML text by `cid:` links; returns the
/// new HTML and the pictures as inline parts. The same picture used twice
/// is attached once; anything but base64 images is dropped.
pub fn inline_data_images(html: &str) -> (String, Vec<Part>) {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(<img\b[^>]*?\bsrc\s*=\s*)(["'])data:([^;,"']*);base64,([^"']*)["']"#).expect("regex")
    });
    let mut parts: Vec<Part> = Vec::new();
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let out = RE.replace_all(html, |c: &regex::Captures<'_>| {
        let (prefix, quote, mime, data) = (&c[1], &c[2], c[3].trim().to_lowercase(), &c[4]);
        let empty = format!("{prefix}{quote}{quote}");
        let ok_type = matches!(
            mime.as_str(),
            "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/bmp" | "image/svg+xml"
        );
        if !ok_type {
            return empty;
        }
        let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
        let Ok(content) = B64.decode(&clean) else { return empty };
        if content.is_empty() || content.len() > MAX_INLINE_IMAGE {
            return empty;
        }
        let key = format!("{mime}:{}:{}", clean.len(), &clean[..clean.len().min(64)]);
        let cid = seen.entry(key).or_insert_with(|| {
            let cid = format!("{}@mails", uuid::Uuid::new_v4());
            let ext = mime.split('/').nth(1).unwrap_or("png").replace("jpeg", "jpg").replace("svg+xml", "svg");
            parts.push(Part {
                filename: format!("image-{}.{ext}", parts.len() + 1),
                content_type: mime.clone(),
                content: content.clone(),
                cid: Some(cid.clone()),
            });
            cid
        });
        format!("{prefix}{quote}cid:{cid}{quote}")
    });
    (out.into_owned(), parts)
}

/// Build the message of the composer (`mail` as sent by the window).
pub fn build(app: &App, account: &Value, mail: &Value) -> ApiResult<Outgoing> {
    let from = identity_of(account, mail["identity"].as_str().unwrap_or_default());
    let mut msg = Outgoing {
        from: from.clone(),
        to: addresses_of(&mail["to"]),
        cc: addresses_of(&mail["cc"]),
        bcc: addresses_of(&mail["bcc"]),
        subject: mail["subject"].as_str().unwrap_or_default().to_string(),
        text: mail["text"].as_str().unwrap_or_default().to_string(),
        html: mail["html"].as_str().unwrap_or_default().to_string(),
        in_reply_to: mail["inReplyTo"].as_str().unwrap_or_default().to_string(),
        references: mail["references"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str().map(str::to_string))
            .collect(),
        ..Default::default()
    };
    for a in mail["attachments"].as_array().into_iter().flatten() {
        let path = Path::new(a["path"].as_str().unwrap_or_default());
        if !app.path_allowed(path) {
            return Err(ApiError::new("An attachment cannot be read.", "ATTACHMENT_MISSING").var("name", path.display().to_string()));
        }
        let content = std::fs::read(path).map_err(|_| {
            ApiError::new("An attachment cannot be read.", "ATTACHMENT_MISSING").var("name", path.display().to_string())
        })?;
        let filename = a["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        msg.attachments.push(Part { content_type: mime_for(&filename).to_string(), filename, content, cid: None });
    }
    if !msg.html.is_empty() {
        let (html, pictures) = inline_data_images(&msg.html);
        msg.html = html;
        msg.attachments.extend(pictures);
    }
    if let Some(p) = mail["priority"].as_str().filter(|p| *p == "high" || *p == "low") {
        msg.priority = p.to_string();
    }
    if crate::json::truthy(&mail["receipt"]) {
        msg.headers.push(("Disposition-Notification-To".into(), from.address.clone()));
    }
    Ok(msg)
}

fn address_list(list: &[Addr]) -> Address<'static> {
    Address::new_list(
        list.iter()
            .map(|a| Address::new_address((!a.name.is_empty()).then(|| a.name.clone()), a.address.clone()))
            .collect(),
    )
}

fn angle(id: &str) -> String {
    id.trim().trim_start_matches('<').trim_end_matches('>').to_string()
}

/// Compile a message into its MIME source. Bcc is kept (own copies in
/// "Sent"); [`without_bcc`] removes it for the recipients.
pub fn compile(msg: &Outgoing) -> ApiResult<Vec<u8>> {
    let mut b = MessageBuilder::new()
        .from(Address::new_address((!msg.from.name.is_empty()).then(|| msg.from.name.clone()), msg.from.address.clone()))
        .subject(Text::new(msg.subject.clone()))
        .date(mail_builder::headers::date::Date::new(chrono::Utc::now().timestamp()));
    if !msg.to.is_empty() {
        b = b.to(address_list(&msg.to));
    }
    if !msg.cc.is_empty() {
        b = b.cc(address_list(&msg.cc));
    }
    if !msg.bcc.is_empty() {
        b = b.bcc(address_list(&msg.bcc));
    }
    let domain = msg.from.address.rsplit('@').next().filter(|d| !d.is_empty()).unwrap_or("mails.local").to_string();
    let id = if msg.message_id.is_empty() { format!("{}@{domain}", uuid::Uuid::new_v4()) } else { angle(&msg.message_id) };
    b = b.message_id(id);
    if !msg.in_reply_to.is_empty() {
        b = b.in_reply_to(angle(&msg.in_reply_to));
    }
    if !msg.references.is_empty() {
        b = b.references(msg.references.iter().map(|r| angle(r)).collect::<Vec<_>>());
    }
    match msg.priority.as_str() {
        "high" => {
            b = b
                .header("X-Priority", Raw::new("1 (Highest)"))
                .header("X-MSMail-Priority", Raw::new("High"))
                .header("Importance", Raw::new("High"));
        }
        "low" => {
            b = b
                .header("X-Priority", Raw::new("5 (Lowest)"))
                .header("X-MSMail-Priority", Raw::new("Low"))
                .header("Importance", Raw::new("Low"));
        }
        _ => {}
    }
    for (name, value) in &msg.headers {
        b = b.header(name.clone(), Raw::new(value.clone()));
    }
    b = b.text_body(if msg.text.is_empty() && msg.html.is_empty() { String::new() } else { msg.text.clone() });
    if !msg.html.is_empty() {
        b = b.html_body(msg.html.clone());
    }
    for a in &msg.attachments {
        b = match &a.cid {
            Some(cid) => b.inline(a.content_type.clone(), cid.clone(), a.content.clone()),
            None => b.attachment(a.content_type.clone(), a.filename.clone(), a.content.clone()),
        };
    }
    b.write_to_vec().map_err(|e| ApiError::msg(e.to_string()))
}

/// The Message-ID a compiled source carries.
pub fn message_id_of(raw: &[u8]) -> String {
    super::mime::parse_headers(raw).message_id
}

/// A message source without its Bcc header (what the recipients get).
pub fn without_bcc(raw: &[u8]) -> Vec<u8> {
    let head = super::mime::header_block(raw);
    let end = head.len();
    let text = String::from_utf8_lossy(head);
    let mut out = String::new();
    let mut skip = false;
    for line in text.split_inclusive('\n') {
        let continued = line.starts_with(' ') || line.starts_with('\t');
        if !continued {
            skip = line.len() >= 4 && line[..4].eq_ignore_ascii_case("bcc:");
        }
        if !skip {
            out.push_str(line);
        }
    }
    let mut v = out.into_bytes();
    v.extend_from_slice(&raw[end..]);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let a = parse_addresses("a@b.c, \"Last, First\" <f@x.org>; Name <n@x.org>");
        assert_eq!(a.len(), 3);
        assert_eq!(a[1].name, "Last, First");
        assert_eq!(a[2].address, "n@x.org");
    }

    #[test]
    fn compiles_and_reads_back() {
        let (html, pics) = inline_data_images(r#"<p>x<img src="data:image/png;base64,iVBORw0KGgo="></p>"#);
        assert_eq!(pics.len(), 1);
        assert!(html.contains("cid:"));
        let msg = Outgoing {
            from: Addr { name: "Anna".into(), address: "anna@example.org".into() },
            to: parse_addresses("bob@example.net"),
            bcc: parse_addresses("secret@example.net"),
            subject: "Grüße".into(),
            text: "Hallo".into(),
            html,
            priority: "high".into(),
            attachments: pics,
            ..Default::default()
        };
        let raw = compile(&msg).unwrap();
        let p = super::super::mime::parse(&raw);
        assert_eq!(p.subject, "Grüße");
        assert_eq!(p.priority(), "high");
        assert_eq!(p.bcc.len(), 1);
        assert!(p.html.contains("data:image/png"));
        let hidden = super::super::mime::parse(&without_bcc(&raw));
        assert!(hidden.bcc.is_empty());
        assert_eq!(hidden.subject, "Grüße");
    }
}
