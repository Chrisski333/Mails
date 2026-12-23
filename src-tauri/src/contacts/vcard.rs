//! vCard 3.0 export and vCard 2.1 / 3.0 / 4.0 import (RFC 6350).

use base64::Engine;
use serde_json::{Value, json};

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace("\r\n", "\\n").replace('\n', "\\n").replace(',', "\\,").replace(';', "\\;")
}

/// Fold a line at 75 bytes (continuation lines start with a space),
/// never inside a UTF-8 character.
pub fn fold(line: &str) -> String {
    let b = line.as_bytes();
    if b.len() <= 75 {
        return line.to_string();
    }
    let mut parts = Vec::new();
    let (mut start, mut limit) = (0, 75);
    while start < b.len() {
        let mut end = (start + limit).min(b.len());
        while end < b.len() && (b[end] & 0xc0) == 0x80 {
            end -= 1;
        }
        parts.push(String::from_utf8_lossy(&b[start..end]).into_owned());
        start = end;
        limit = 74;
    }
    parts.join("\r\n ")
}

fn type_out(t: &str) -> &'static str {
    match t {
        "home" => "HOME",
        "work" => "WORK",
        "mobile" => "CELL",
        _ => "OTHER",
    }
}

fn s<'a>(c: &'a Value, k: &str) -> &'a str {
    c[k].as_str().unwrap_or_default()
}

pub fn to_vcard(c: &Value) -> String {
    let mut lines = vec!["BEGIN:VCARD".to_string(), "VERSION:3.0".into(), format!("UID:{}", esc(s(c, "uid")))];
    let first_email = c["emails"][0]["value"].as_str().unwrap_or_default();
    lines.push(format!("FN:{}", esc(if s(c, "name").is_empty() { first_email } else { s(c, "name") })));
    lines.push(format!("N:{};{};;;", esc(s(c, "last")), esc(s(c, "first"))));
    if !s(c, "org").is_empty() {
        lines.push(format!("ORG:{}", esc(s(c, "org"))));
    }
    if !s(c, "title").is_empty() {
        lines.push(format!("TITLE:{}", esc(s(c, "title"))));
    }
    for e in c["emails"].as_array().into_iter().flatten() {
        let t = if e["type"] == "mobile" { "OTHER" } else { type_out(s(e, "type")) };
        lines.push(format!("EMAIL;TYPE=INTERNET,{t}:{}", esc(s(e, "value"))));
    }
    for p in c["phones"].as_array().into_iter().flatten() {
        let t = if p["type"] == "mobile" { "CELL".to_string() } else { format!("{},VOICE", type_out(s(p, "type"))) };
        lines.push(format!("TEL;TYPE={t}:{}", esc(s(p, "value"))));
    }
    for a in c["addresses"].as_array().into_iter().flatten() {
        let t = if a["type"] == "mobile" { "OTHER" } else { type_out(s(a, "type")) };
        lines.push(format!(
            "ADR;TYPE={t}:;;{};{};{};{};{}",
            esc(s(a, "street")),
            esc(s(a, "city")),
            esc(s(a, "region")),
            esc(s(a, "zip")),
            esc(s(a, "country"))
        ));
    }
    for (k, name) in [("birthday", "BDAY"), ("website", "URL"), ("notes", "NOTE")] {
        if !s(c, k).is_empty() {
            lines.push(format!("{name}:{}", if k == "birthday" { s(c, k).to_string() } else { esc(s(c, k)) }));
        }
    }
    let cats: Vec<String> = c["categories"].as_array().into_iter().flatten().filter_map(Value::as_str).map(esc).collect();
    if !cats.is_empty() {
        lines.push(format!("CATEGORIES:{}", cats.join(",")));
    }
    if let Some(rest) = s(c, "photo").strip_prefix("data:image/") {
        if let Some((t, data)) = rest.split_once(";base64,") {
            lines.push(format!("PHOTO;ENCODING=b;TYPE={}:{data}", t.to_uppercase()));
        }
    }
    if !s(c, "rev").is_empty() {
        lines.push(format!("REV:{}", s(c, "rev")));
    }
    lines.push("END:VCARD".into());
    lines.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
}

pub fn export(list: &[Value]) -> String {
    list.iter().map(to_vcard).collect()
}

fn unesc(v: &str) -> String {
    let mut out = String::new();
    let mut it = v.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.peek() {
                Some('n' | 'N') => {
                    it.next();
                    out.push('\n');
                }
                Some(&x @ ('\\' | ',' | ';' | ':')) => {
                    it.next();
                    out.push(x);
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn split_unescaped(v: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            cur.push(c);
            if let Some(n) = it.next() {
                cur.push(n);
            }
        } else if c == sep {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn decode_qp(value: &str, charset: &str) -> String {
    let s = value.replace("=\r\n", "").replace("=\n", "");
    let b = s.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'=' && i + 2 < b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(n) => {
                bytes.push(n);
                i += 3;
            }
            None => {
                bytes.push(b[i]);
                i += 1;
            }
        }
    }
    let enc = encoding_rs::Encoding::for_label(charset.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    enc.decode(&bytes).0.into_owned()
}

fn logical_lines(text: &str) -> Vec<String> {
    let text = text.trim_start_matches('\u{feff}');
    let mut out: Vec<String> = Vec::new();
    for line in text.split("\r\n").flat_map(|l| l.split('\n')).flat_map(|l| l.split('\r')) {
        if (line.starts_with(' ') || line.starts_with('\t')) && !out.is_empty() {
            out.last_mut().expect("line").push_str(&line[1..]);
            continue;
        }
        if let Some(prev) = out.last_mut() {
            let name = prev.split(':').next().unwrap_or_default().to_uppercase();
            if name.contains("QUOTED-PRINTABLE") && prev.ends_with('=') {
                prev.push('\n');
                prev.push_str(line);
                continue;
            }
        }
        out.push(line.to_string());
    }
    out
}

struct Line {
    name: String,
    types: Vec<String>,
    params: Vec<(String, String)>,
    value: String,
}

fn parse_line(line: &str) -> Option<Line> {
    let mut quoted = false;
    let colon = line.char_indices().find(|&(_, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ':' && !quoted
    })?.0;
    let mut head = line[..colon].split(';');
    let raw_name = head.next().unwrap_or_default();
    let name = raw_name.rsplit_once('.').map_or(raw_name, |(_, n)| n).to_uppercase();
    let mut types = Vec::new();
    let mut params = Vec::new();
    for p in head {
        match p.split_once('=') {
            None => types.push(p.to_lowercase()),
            Some((k, v)) => {
                let k = k.to_uppercase();
                let v = v.trim_matches('"');
                if k == "TYPE" {
                    types.extend(v.to_lowercase().split(',').map(str::to_string));
                } else {
                    params.push((k, v.to_string()));
                }
            }
        }
    }
    let param = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let mut value = line[colon + 1..].to_string();
    if param("ENCODING").eq_ignore_ascii_case("quoted-printable") || types.iter().any(|t| t == "quoted-printable") {
        value = decode_qp(&value, &param("CHARSET"));
    }
    Some(Line { name, types, params, value })
}

fn type_of(types: &[String], phone: bool) -> &'static str {
    let has = |t: &str| types.iter().any(|x| x == t);
    if phone && (has("cell") || has("mobile")) {
        "mobile"
    } else if has("work") {
        "work"
    } else if has("home") {
        "home"
    } else {
        "other"
    }
}

fn parse_date(v: &str) -> String {
    let d: String = v.trim().chars().filter(|c| c.is_ascii_digit()).take(8).collect();
    let ok = regex::Regex::new(r"^\d{4}-?\d{2}-?\d{2}").expect("regex").is_match(v.trim());
    if ok && d.len() == 8 { format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8]) } else { String::new() }
}

fn photo_of(l: &Line) -> String {
    let v: String = l.value.split_whitespace().collect();
    let lower = v.to_lowercase();
    for t in ["jpeg", "png", "gif", "webp"] {
        if lower.starts_with(&format!("data:image/{t};base64,")) {
            return format!("data:image/{t}{}", &v[11 + t.len()..]);
        }
    }
    let enc = l.params.iter().find(|(k, _)| k == "ENCODING").map(|(_, v)| v.to_lowercase()).unwrap_or_default();
    if enc != "b" && enc != "base64" && !l.types.iter().any(|t| t == "base64") {
        return String::new();
    }
    let t = l.types.iter().find(|x| ["jpeg", "jpg", "png", "gif", "webp"].contains(&x.as_str())).map_or("jpeg", |t| if t == "jpg" { "jpeg" } else { t });
    if base64::engine::general_purpose::STANDARD.decode(&v).is_err() {
        return String::new();
    }
    format!("data:image/{t};base64,{v}")
}

/// Contacts of a vCard file (not yet normalised).
pub fn parse(text: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let mut c: Option<Value> = None;
    for line in logical_lines(text) {
        let t = line.trim();
        if t.eq_ignore_ascii_case("BEGIN:VCARD") {
            c = Some(json!({ "emails": [], "phones": [], "addresses": [], "categories": [] }));
            continue;
        }
        if t.eq_ignore_ascii_case("END:VCARD") {
            if let Some(x) = c.take() {
                out.push(x);
            }
            continue;
        }
        let (Some(c), Some(l)) = (c.as_mut(), parse_line(&line)) else { continue };
        let push = |c: &mut Value, k: &str, v: Value| c[k].as_array_mut().expect("array").push(v);
        match l.name.as_str() {
            "UID" => {
                let u = unesc(&l.value);
                c["uid"] = json!(u.strip_prefix("urn:uuid:").or(u.strip_prefix("URN:UUID:")).unwrap_or(&u));
            }
            "FN" => c["name"] = json!(unesc(&l.value)),
            "N" => {
                let parts: Vec<String> = split_unescaped(&l.value, ';').iter().map(|p| unesc(p)).collect();
                c["last"] = json!(parts.first().cloned().unwrap_or_default());
                c["first"] = json!(parts.get(1).cloned().unwrap_or_default());
            }
            "ORG" => c["org"] = json!(split_unescaped(&l.value, ';').iter().map(|p| unesc(p)).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ")),
            "TITLE" => c["title"] = json!(unesc(&l.value)),
            "EMAIL" => {
                let v = unesc(&l.value);
                let v = if v.to_lowercase().starts_with("mailto:") { v[7..].to_string() } else { v };
                push(c, "emails", json!({ "type": type_of(&l.types, false), "value": v }));
            }
            "TEL" => {
                let v = unesc(&l.value);
                let v = if v.to_lowercase().starts_with("tel:") { v[4..].to_string() } else { v };
                push(c, "phones", json!({ "type": type_of(&l.types, true), "value": v }));
            }
            "ADR" => {
                let p: Vec<String> = split_unescaped(&l.value, ';').iter().map(|p| unesc(p)).collect();
                let g = |i: usize| p.get(i).cloned().unwrap_or_default();
                push(c, "addresses", json!({ "type": type_of(&l.types, false), "street": g(2), "city": g(3), "region": g(4), "zip": g(5), "country": g(6) }));
            }
            "BDAY" => c["birthday"] = json!(parse_date(&l.value)),
            "URL" => {
                if c["website"].as_str().is_none_or(str::is_empty) {
                    c["website"] = json!(unesc(&l.value));
                }
            }
            "NOTE" => c["notes"] = json!(unesc(&l.value)),
            "CATEGORIES" => {
                for x in split_unescaped(&l.value, ',') {
                    let x = unesc(&x).trim().to_string();
                    if !x.is_empty() {
                        push(c, "categories", json!(x));
                    }
                }
            }
            "PHOTO" => {
                let p = photo_of(&l);
                if !p.is_empty() {
                    c["photo"] = json!(p);
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let c = json!({ "uid": "u1", "name": "Anna Müller", "first": "Anna", "last": "Müller", "emails": [{ "type": "work", "value": "anna@example.org" }],
            "phones": [{ "type": "mobile", "value": "+49 1" }], "addresses": [{ "type": "home", "street": "Weg 1; Hof", "city": "Ort", "region": "", "zip": "1", "country": "DE" }],
            "notes": "Zeile 1\nZeile 2, mehr", "categories": ["Work"], "rev": "2026-01-01T00:00:00.000Z" });
        let back = &parse(&to_vcard(&c))[0];
        assert_eq!(back["name"], "Anna Müller");
        assert_eq!(back["addresses"][0]["street"], "Weg 1; Hof");
        assert_eq!(back["notes"], "Zeile 1\nZeile 2, mehr");
        assert_eq!(back["phones"][0]["type"], "mobile");
        let old = parse("BEGIN:VCARD\r\nVERSION:2.1\r\nN;CHARSET=ISO-8859-1;ENCODING=QUOTED-PRINTABLE:M=FCller;J=F6rg\r\nTEL;WORK:123\r\nEND:VCARD\r\n");
        assert_eq!(old[0]["last"], "Müller");
        assert_eq!(old[0]["phones"][0]["type"], "work");
    }
}
