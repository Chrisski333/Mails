//! The MIME side of encryption and signatures.
//!
//! `protect` turns a finished message into a signed and/or encrypted one:
//! * OpenPGP: PGP/MIME (RFC 3156), "multipart/signed" with an
//!   "application/pgp-signature" part, or "multipart/encrypted" with
//!   "application/pgp-encrypted" (signed in the same step)
//! * S/MIME (RFC 8551): "multipart/signed" with "application/pkcs7-signature",
//!   or "application/pkcs7-mime; smime-type=enveloped-data" around the
//!   signed message
//!
//! The headers that describe the message (From, To, Subject, Date, ...)
//! stay outside, where every server and program needs them, and are
//! repeated inside the protected part ("protected headers", RFC 9788).
//! With `protect_subject` the outer subject becomes "..." (as Thunderbird).
//!
//! `unwrap` goes the other way when a message is read: it decrypts and/or
//! checks signatures layer by layer and returns a plain message plus a
//! description of what it found.
//!
//! Everything works on "Latin-1 strings" (one char per byte), so signed
//! parts are checked on exactly the bytes that were signed.

use crate::error::ApiResult;
use base64::Engine;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Headers repeated inside the protected part (never Bcc).
const PROTECTED: [&str; 11] = ["from", "to", "cc", "reply-to", "subject", "date", "message-id", "in-reply-to", "references", "followup-to", "sender"];
/// Deepest nesting of protection layers that is unwrapped.
const MAX_DEPTH: usize = 5;

/* ------------------------------------------------------------------ */
/* Small MIME helpers                                                  */
/* ------------------------------------------------------------------ */

/// Bytes as a Latin-1 string (one char per byte).
pub fn l1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}
/// A Latin-1 string back to bytes.
pub fn bytes(s: &str) -> Vec<u8> {
    s.chars().map(|c| c as u32 as u8).collect()
}

/// Split an entity into header block and body.
pub fn split(s: &str) -> (&str, &str) {
    let crlf = s.find("\r\n\r\n").map(|i| (i, 4));
    let lf = s.find("\n\n").map(|i| (i, 2));
    match [crlf, lf].into_iter().flatten().min_by_key(|(i, _)| *i) {
        Some((i, n)) => (&s[..i], &s[i + n..]),
        None => (s.trim_end_matches(['\r', '\n']), ""),
    }
}

/// One header line: name and the raw text (folded lines kept, with CRLF).
#[derive(Clone, Debug)]
pub struct Header {
    pub name: String,
    pub raw: String,
}

/// Header lines of a header block.
pub fn headers(head: &str) -> Vec<Header> {
    let mut out: Vec<Header> = Vec::new();
    for line in head.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            let last = out.last_mut().expect("not empty");
            last.raw.push_str("\r\n");
            last.raw.push_str(line);
            continue;
        }
        if let Some(i) = line.find(':').filter(|&i| i > 0) {
            out.push(Header { name: line[..i].trim().to_string(), raw: line.to_string() });
        }
    }
    out
}

/// Unfolded value of the first header with that name ("" if none).
pub fn value(list: &[Header], name: &str) -> String {
    list.iter()
        .find(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| {
            let v = &h.raw[h.raw.find(':').map(|i| i + 1).unwrap_or(0)..];
            let re = regex::Regex::new(r"\r?\n[ \t]+").expect("regex");
            re.replace_all(v, " ").trim().to_string()
        })
        .unwrap_or_default()
}

/// A Content-Type: value (lower case) and parameters (names lower case).
pub struct ContentType {
    pub value: String,
    pub params: HashMap<String, String>,
}

/// Parse a header value with parameters ("text/plain; charset=utf-8").
pub fn parse_params(v: &str) -> ContentType {
    let mut parts: Vec<String> = Vec::new();
    let (mut cur, mut quoted, mut escaped) = (String::new(), false, false);
    for c in v.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
        } else if c == '\\' && quoted {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if c == ';' && !quoted {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    let value = parts.first().map(|p| p.trim().to_lowercase()).unwrap_or_default();
    let mut params = HashMap::new();
    for p in parts.iter().skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            params.insert(k.trim().to_lowercase().trim_end_matches('*').to_string(), v.trim().to_string());
        }
    }
    ContentType { value, params }
}

pub fn content_type(list: &[Header]) -> ContentType {
    let v = value(list, "content-type");
    parse_params(if v.is_empty() { "text/plain" } else { &v })
}

/// CRLF line ends everywhere (the canonical form that is signed).
pub fn canon(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// The parts of a multipart body, each exactly as it stands between its
/// boundary lines (the line break before a boundary belongs to it).
pub fn parts(body: &str, boundary: &str) -> Vec<String> {
    let mut out = Vec::new();
    let delim = format!("--{boundary}");
    let mut pos = 0;
    let mut start: Option<usize> = None;
    for line_full in body.split_inclusive('\n') {
        let line = line_full.trim_end_matches('\n').trim_end_matches('\r');
        let rest = line.strip_prefix(delim.as_str());
        let is_delim = rest.is_some_and(|r| {
            let r = r.strip_prefix("--").unwrap_or(r);
            r.trim_matches([' ', '\t']).is_empty()
        });
        if is_delim && !boundary.is_empty() {
            if let Some(s) = start {
                let mut end = pos;
                if body[..end].ends_with("\r\n") {
                    end -= 2;
                } else if body[..end].ends_with('\n') {
                    end -= 1;
                }
                out.push(body[s..end.max(s)].to_string());
            }
            if rest.is_some_and(|r| r.starts_with("--")) {
                return out;
            }
            start = Some(pos + line_full.len());
        }
        pos += line_full.len();
    }
    out
}

/// Decoded body of an entity by its Content-Transfer-Encoding.
pub fn decoded_body(entity: &str) -> Vec<u8> {
    let (head, body) = split(entity);
    match value(&headers(head), "content-transfer-encoding").to_lowercase().as_str() {
        "base64" => {
            // Lenient: line breaks and stray characters ignored, padding optional.
            let clean: String = body.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/')).collect();
            let engine = base64::engine::GeneralPurpose::new(
                &base64::alphabet::STANDARD,
                base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
            );
            engine.decode(clean).unwrap_or_default()
        }
        "quoted-printable" => decode_qp(body),
        _ => bytes(body),
    }
}

/// Decode quoted-printable text (RFC 2045) to bytes.
fn decode_qp(text: &str) -> Vec<u8> {
    let trailing = regex::Regex::new(r"[ \t]+(\r?\n)").expect("regex");
    let s = trailing.replace_all(text, "$1").replace("=\r\n", "").replace("=\n", "");
    let b = bytes(&s);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'='
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|c| (*c as char).to_digit(16)), b.get(i + 2).and_then(|c| (*c as char).to_digit(16))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// A new random MIME boundary.
fn boundary() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    let hex: String = (0..12).map(|_| format!("{:02x}", rng.random::<u8>())).collect();
    format!("----=_Mails_{hex}")
}

/// Base64 in lines of 76 characters with CRLF.
fn base64_lines(b: &[u8]) -> String {
    let s = base64::engine::general_purpose::STANDARD.encode(b);
    s.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect::<Vec<_>>().join("\r\n")
}

/* ------------------------------------------------------------------ */
/* Sending                                                             */
/* ------------------------------------------------------------------ */

/// Split a finished message into the outer headers and the inner entity
/// (content with its Content-* headers and the protected headers).
fn separate(raw: &str) -> (Vec<Header>, String) {
    let (head, body) = split(raw);
    let list = headers(head);
    let is_content = |h: &Header| h.name.to_lowercase().starts_with("content-");
    let outer: Vec<Header> = list.iter().filter(|h| !is_content(h) && !h.name.eq_ignore_ascii_case("mime-version")).cloned().collect();
    // protected-headers="v1": the receiving program knows that the headers
    // inside are the real ones (RFC 9788; Thunderbird, K-9, Delta Chat).
    let mut inner: Vec<String> = Vec::new();
    let mut has_ct = false;
    for h in list.iter().filter(|h| is_content(h)) {
        if h.name.eq_ignore_ascii_case("content-type") {
            has_ct = true;
            inner.push(format!("{};\r\n protected-headers=\"v1\"", h.raw));
        } else {
            inner.push(h.raw.clone());
        }
    }
    if !has_ct {
        inner.insert(0, "Content-Type: text/plain; charset=utf-8; protected-headers=\"v1\"".into());
    }
    for h in &outer {
        if PROTECTED.contains(&h.name.to_lowercase().as_str()) {
            inner.push(h.raw.clone());
        }
    }
    (outer, format!("{}\r\n\r\n{}", inner.join("\r\n"), body))
}

/// The final message from outer headers, Content-Type lines and body.
fn assemble(outer: &[Header], type_lines: &[String], body: &str, protect_subject: bool) -> String {
    let head: Vec<String> = outer.iter().map(|h| if protect_subject && h.name.eq_ignore_ascii_case("subject") { "Subject: ...".to_string() } else { h.raw.clone() }).collect();
    format!("{}\r\nMIME-Version: 1.0\r\n{}\r\n\r\n{}", head.join("\r\n"), type_lines.join("\r\n"), body)
}

/// What to do and with which keys.
pub struct Protect {
    /// "pgp" or "smime"
    pub method: String,
    pub sign: bool,
    pub encrypt: bool,
    pub protect_subject: bool,
    pub pgp_secret: String,
    /// Public keys of all recipients and the own one.
    pub pgp_publics: Vec<String>,
    pub smime_key: String,
    pub smime_cert: String,
    pub smime_chain: Vec<String>,
    /// Certificates of all recipients and the own one.
    pub smime_certs: Vec<String>,
}

/// Sign and/or encrypt a finished message (CRLF line ends).
pub fn protect(raw: &[u8], o: &Protect) -> ApiResult<Vec<u8>> {
    if !o.sign && !o.encrypt {
        return Ok(raw.to_vec());
    }
    let s = l1(raw);
    let (outer, inner) = separate(&s);
    let entity = canon(&inner);
    let b = boundary();
    if o.method == "pgp" {
        if o.encrypt {
            let armored = super::pgp::encrypt(&bytes(&entity), &o.pgp_publics, if o.sign { &o.pgp_secret } else { "" })?;
            let body = format!(
                "This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n--{b}\r\nContent-Type: application/pgp-encrypted\r\nContent-Description: PGP/MIME version identification\r\n\r\nVersion: 1\r\n\r\n--{b}\r\nContent-Type: application/octet-stream; name=\"encrypted.asc\"\r\nContent-Description: OpenPGP encrypted message\r\nContent-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n{}\r\n--{b}--\r\n",
                canon(&armored)
            );
            let ct = format!("Content-Type: multipart/encrypted;\r\n protocol=\"application/pgp-encrypted\";\r\n boundary=\"{b}\"");
            return Ok(bytes(&assemble(&outer, &[ct], &body, o.protect_subject)));
        }
        let (signature, micalg) = super::pgp::sign_detached(&bytes(&entity), &o.pgp_secret)?;
        let body = format!(
            "This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n--{b}\r\n{entity}\r\n--{b}\r\nContent-Type: application/pgp-signature; name=\"OpenPGP_signature.asc\"\r\nContent-Description: OpenPGP digital signature\r\nContent-Disposition: attachment; filename=\"OpenPGP_signature.asc\"\r\n\r\n{}\r\n--{b}--\r\n",
            canon(&signature)
        );
        let ct = format!("Content-Type: multipart/signed; micalg={micalg};\r\n protocol=\"application/pgp-signature\";\r\n boundary=\"{b}\"");
        return Ok(bytes(&assemble(&outer, &[ct], &body, false)));
    }
    // S/MIME: sign first (also when encrypting with a signature), then encrypt.
    let mut content = entity.clone();
    if o.sign {
        let der = super::smime::sign(&bytes(&entity), &o.smime_key, &o.smime_cert, &o.smime_chain)?;
        // micalg names the hash of the own key (SHA-256, larger for P-384 / P-521 / Ed25519).
        let micalg = super::smime::micalg_for(&o.smime_key);
        let ct = format!("Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\";\r\n micalg={micalg}; boundary=\"{b}\"");
        let body = format!(
            "This is a cryptographically signed message in MIME format.\r\n\r\n--{b}\r\n{entity}\r\n--{b}\r\nContent-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"smime.p7s\"\r\nContent-Description: S/MIME Cryptographic Signature\r\n\r\n{}\r\n\r\n--{b}--\r\n",
            base64_lines(&der)
        );
        if !o.encrypt {
            return Ok(bytes(&assemble(&outer, &[ct], &body, false)));
        }
        content = format!("{ct}\r\n\r\n{body}");
    }
    let der = super::smime::encrypt(&bytes(&content), &o.smime_certs)?;
    let lines = [
        "Content-Type: application/pkcs7-mime; smime-type=enveloped-data;\r\n name=\"smime.p7m\"".to_string(),
        "Content-Transfer-Encoding: base64".into(),
        "Content-Disposition: attachment; filename=\"smime.p7m\"".into(),
        "Content-Description: S/MIME Encrypted Message".into(),
    ];
    Ok(bytes(&assemble(&outer, &lines, &format!("{}\r\n", base64_lines(&der)), o.protect_subject)))
}

/* ------------------------------------------------------------------ */
/* Reading                                                             */
/* ------------------------------------------------------------------ */

/// Put an unwrapped inner entity back under the outer headers. Protected
/// headers inside replace the outer ones (RFC 9788), so the real subject
/// of a message sent with "..." outside is shown.
pub fn merge(outer: &[Header], inner_entity: &str) -> String {
    let (head, body) = split(inner_entity);
    let inner = headers(head);
    let inner_names: Vec<String> = inner.iter().map(|h| h.name.to_lowercase()).collect();
    let is_protected = value(&inner, "content-type").to_lowercase().contains("protected-headers");
    let placeholder = regex::Regex::new(r"(?i)^(\.\.\.|…|\[\.\.\.\]|encrypted message)$").expect("regex");
    let outer_subject_placeholder = placeholder.is_match(&value(outer, "subject"));
    let keep: Vec<&Header> = outer
        .iter()
        .filter(|h| {
            let n = h.name.to_lowercase();
            if n.starts_with("content-") || n == "mime-version" {
                return false;
            }
            // Only protected-headers messages (or "..." subjects) may change the outer headers.
            !(inner_names.contains(&n) && PROTECTED.contains(&n.as_str()) && (is_protected || (n == "subject" && outer_subject_placeholder)))
        })
        .collect();
    let from_inner: Vec<&Header> = inner
        .iter()
        .filter(|h| {
            let n = h.name.to_lowercase();
            n.starts_with("content-") || (PROTECTED.contains(&n.as_str()) && !keep.iter().any(|k| k.name.eq_ignore_ascii_case(&n)))
        })
        .collect();
    let lines: Vec<&str> = keep.iter().chain(from_inner.iter()).map(|h| h.raw.as_str()).collect();
    format!("{}\r\nMIME-Version: 1.0\r\n\r\n{}", lines.join("\r\n"), body)
}

/// What the reading side provides (keys, signature descriptions).
pub trait Ctx {
    /// Decrypt an armored OpenPGP message: (data, description of signatures inside or null).
    fn pgp_decrypt(&self, armored: &str) -> impl Future<Output = ApiResult<(Vec<u8>, Value)>> + Send;
    /// Check a detached OpenPGP signature: description.
    fn pgp_verify(&self, data: &[u8], armored_signature: &str) -> impl Future<Output = Value> + Send;
    fn smime_decrypt(&self, der: &[u8]) -> impl Future<Output = ApiResult<Vec<u8>>> + Send;
    /// Check an S/MIME signature: (description, signed content).
    fn smime_verify(&self, der: &[u8], content: Option<&[u8]>) -> impl Future<Output = (Value, Option<Vec<u8>>)> + Send;
}

/// Is a DER structure CMS SignedData (and not EnvelopedData)?
fn is_signed_data(der: &[u8]) -> bool {
    const OID: [u8; 11] = [0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
    der[..der.len().min(32)].windows(OID.len()).any(|w| w == OID)
}

fn is_pkcs7(ct: &ContentType) -> bool {
    let name = ct.params.get("name").map(|n| n.to_lowercase()).unwrap_or_default();
    ct.value == "application/pkcs7-mime" || ct.value == "application/x-pkcs7-mime" || (ct.value == "application/octet-stream" && name.ends_with(".p7m"))
}

/// Decrypt and check a message: (plain message, security description).
pub async fn unwrap<C: Ctx + Sync>(raw: &[u8], ctx: &C) -> (Vec<u8>, Value) {
    let mut s = l1(raw);
    let mut encrypted: Value = Value::Null;
    let mut signature: Value = Value::Null;
    let mut error: Value = Value::Null;
    let mut detail = String::new();
    for _ in 0..MAX_DEPTH {
        let (head, body) = split(&s);
        let list = headers(head);
        let ct = content_type(&list);
        // OpenPGP/MIME encrypted
        if ct.value == "multipart/encrypted" && ct.params.get("protocol").is_some_and(|p| p.to_lowercase().contains("pgp-encrypted")) {
            let ps = parts(body, ct.params.get("boundary").map(String::as_str).unwrap_or(""));
            let armored = ps.get(1).map(|p| l1(&decoded_body(p))).unwrap_or_default();
            encrypted = json!("pgp");
            match ctx.pgp_decrypt(&armored).await {
                Ok((data, sigs)) => {
                    if !sigs.is_null() {
                        signature = sigs;
                    }
                    s = merge(&list, &l1(&data));
                    continue;
                }
                Err(e) => {
                    error = json!(if e.code == "PGP_NO_KEY" { "noKey" } else { "decryptFailed" });
                    detail = e.message;
                    break;
                }
            }
        }
        // S/MIME encrypted or opaque signed
        if is_pkcs7(&ct) {
            let der = decoded_body(&s);
            let smime_type = ct.params.get("smime-type").map(|t| t.to_lowercase()).unwrap_or_default();
            if smime_type == "signed-data" || (smime_type.is_empty() && is_signed_data(&der)) {
                let (desc, content) = ctx.smime_verify(&der, None).await;
                signature = desc;
                let Some(content) = content else { break };
                s = merge(&list, &l1(&content));
                continue;
            }
            encrypted = json!("smime");
            match ctx.smime_decrypt(&der).await {
                Ok(data) => {
                    s = merge(&list, &l1(&data));
                    continue;
                }
                Err(e) => {
                    error = json!(match e.code.as_str() {
                        "SMIME_NO_KEY" => "noKey",
                        "SMIME_UNSUPPORTED" => "unsupported",
                        _ => "decryptFailed",
                    });
                    detail = e.message;
                    break;
                }
            }
        }
        // Detached signature (OpenPGP or S/MIME)
        if ct.value == "multipart/signed" {
            let ps = parts(body, ct.params.get("boundary").map(String::as_str).unwrap_or(""));
            if ps.len() < 2 {
                break;
            }
            let signed = bytes(&canon(&ps[0]));
            let sig_type = content_type(&headers(split(&ps[1]).0)).value;
            let protocol = ct.params.get("protocol").cloned().unwrap_or(sig_type).to_lowercase();
            // Only the outermost signature is reported (an inner one counts
            // when there was none outside, e.g. inside an encrypted message).
            if protocol.contains("pgp-signature") {
                let d = ctx.pgp_verify(&signed, &l1(&decoded_body(&ps[1]))).await;
                if signature.is_null() {
                    signature = d;
                }
            } else if protocol.contains("pkcs7-signature") {
                let (d, _) = ctx.smime_verify(&decoded_body(&ps[1]), Some(&signed)).await;
                if signature.is_null() {
                    signature = d;
                }
            }
            s = merge(&list, &ps[0]);
            continue;
        }
        break;
    }
    let mut security = json!({ "encrypted": encrypted, "signature": signature, "error": error });
    if !detail.is_empty() {
        security["errorDetail"] = json!(detail);
    }
    (bytes(&s), security)
}

/// Is the message protected at all (worth calling unwrap)? Cheap test on
/// the top-level Content-Type.
pub fn looks_protected(raw: &[u8]) -> bool {
    let s = l1(&raw[..raw.len().min(64 * 1024)]);
    let ct = content_type(&headers(split(&s).0));
    ct.value == "multipart/encrypted" || ct.value == "multipart/signed" || is_pkcs7(&ct)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_and_merge() {
        let body = "pre\r\n--b\r\nA: 1\r\n\r\nx\r\n--b\r\nB: 2\r\n\r\ny\r\n--b--\r\n";
        assert_eq!(parts(body, "b"), vec!["A: 1\r\n\r\nx".to_string(), "B: 2\r\n\r\ny".to_string()]);
        let ct = parse_params("multipart/signed; protocol=\"application/pgp-signature\"; micalg=pgp-sha256; boundary=\"x;y\"");
        assert_eq!(ct.params["boundary"], "x;y");
        let outer = headers("From: a@b\r\nSubject: ...\r\nContent-Type: multipart/encrypted");
        let merged = merge(&outer, "Content-Type: text/plain; protected-headers=\"v1\"\r\nSubject: Real\r\n\r\nHi");
        assert!(merged.contains("Subject: Real") && !merged.contains("Subject: ..."));
        assert_eq!(decode_qp("a=3Db=\r\nc"), b"a=bc");
    }
}

#[cfg(test)]
mod round_trip {
    use super::*;
    use crate::crypto::{pgp, smime};

    /// Reading side with fixed keys.
    struct Keys {
        pgp_secret: String,
        pgp_public: String,
        smime_own: Vec<(String, String)>,
        ca: Vec<crate::crypto::x509::Cert>,
    }

    impl Ctx for Keys {
        async fn pgp_decrypt(&self, armored: &str) -> ApiResult<(Vec<u8>, Value)> {
            let (data, sigs) = pgp::decrypt(armored.as_bytes(), std::slice::from_ref(&self.pgp_secret), std::slice::from_ref(&self.pgp_public))?;
            Ok((data, json!({ "status": if sigs.first().and_then(|s| s.valid) == Some(true) { "good" } else { "bad" } })))
        }
        async fn pgp_verify(&self, data: &[u8], sig: &str) -> Value {
            let r = pgp::verify_detached(data, sig, std::slice::from_ref(&self.pgp_public)).unwrap();
            json!({ "status": if r[0].valid == Some(true) { "good" } else { "bad" } })
        }
        async fn smime_decrypt(&self, der: &[u8]) -> ApiResult<Vec<u8>> {
            smime::decrypt(der, &self.smime_own)
        }
        async fn smime_verify(&self, der: &[u8], content: Option<&[u8]>) -> (Value, Option<Vec<u8>>) {
            let v = smime::verify(der, content, &self.ca);
            (json!({ "status": v.status, "trusted": v.trusted }), v.content)
        }
    }

    #[tokio::test]
    async fn protect_and_unwrap() {
        let (pgp_public, pgp_secret, _) = pgp::generate("Anna", &["anna@example.org".into()]).unwrap();
        let (ca_key, _) = smime::tests::rsa_key();
        let ca = smime::tests::make_cert(&ca_key, "Test CA", "", None, true);
        let (key, key_pem) = smime::tests::rsa_key();
        let cert = smime::tests::make_cert(&key, "Anna", "anna@example.org", Some((&ca_key, &ca)), false);
        let keys = Keys { pgp_secret: pgp_secret.clone(), pgp_public: pgp_public.clone(), smime_own: vec![(key_pem.clone(), cert.pem())], ca: vec![ca] };
        let raw = b"From: anna@example.org\r\nTo: bob@example.org\r\nSubject: Geheim\r\nMessage-ID: <1@example.org>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nGr\xc3\xbc\xc3\x9fe\r\n";
        for method in ["pgp", "smime"] {
            for (sign, encrypt) in [(true, false), (false, true), (true, true)] {
                let o = Protect {
                    method: method.into(),
                    sign,
                    encrypt,
                    protect_subject: encrypt,
                    pgp_secret: pgp_secret.clone(),
                    pgp_publics: vec![pgp_public.clone()],
                    smime_key: key_pem.clone(),
                    smime_cert: cert.pem(),
                    smime_chain: vec![],
                    smime_certs: vec![cert.pem()],
                };
                let out = protect(raw, &o).unwrap();
                assert!(looks_protected(&out), "{method} {sign} {encrypt}");
                if encrypt {
                    assert!(l1(&out).contains("Subject: ...") && !l1(&out).contains("Gr\u{c3}"));
                }
                let (plain, sec) = unwrap(&out, &keys).await;
                let text = l1(&plain);
                assert!(text.contains("Subject: Geheim"), "{method} {sign} {encrypt}: {text}");
                assert!(text.contains("Gr\u{c3}\u{bc}\u{c3}\u{9f}e"), "{method} {sign} {encrypt}");
                if sign {
                    assert_eq!(sec["signature"]["status"], "good", "{method} {sign} {encrypt}: {sec}");
                }
                if encrypt {
                    assert_eq!(sec["encrypted"], method);
                }
                // The result is a normal message again.
                let parsed = crate::mail::mime::parse(&plain);
                assert_eq!(parsed.subject, "Geheim");
                assert_eq!(parsed.text.trim(), "Grüße");
            }
        }
    }
}
