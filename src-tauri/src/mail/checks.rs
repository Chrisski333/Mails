//! Checks and small helpers around single messages:
//!
//! * `sender_check`  – the receiving server's SPF / DKIM / DMARC verdict
//!   (Authentication-Results header, RFC 8601);
//! * `lookalike`     – a sender domain that imitates a known one
//!   (homoglyphs, typos, the real name hidden in a longer domain, another
//!   top-level domain) for the phishing hint of first contacts;
//! * `assess`        – how dangerous an attachment is (programs, macros,
//!   disguised file types, programs in archives, …);
//! * `unsubscribe_of`/`list_key` – List-Unsubscribe (RFC 2369 / 8058);
//! * `receipt_address`/`build_receipt` – read receipts (RFC 8098).

use base64::Engine;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

/* ------------------------------------------------------------------ */
/* Authentication-Results                                              */
/* ------------------------------------------------------------------ */

/// { server, spf, dkim, dmarc } of one Authentication-Results value.
pub fn parse_auth_results(value: &str) -> Value {
    let comments = regex::Regex::new(r"\([^()]*\)").expect("regex");
    let text = comments.replace_all(&value.replace("\r\n", " ").replace('\n', " "), " ").to_string();
    let mut parts = text.split(';');
    let server = parts.next().unwrap_or_default().split_whitespace().next().unwrap_or_default().to_string();
    let method = regex::Regex::new(r"(?i)^(spf|dkim|dmarc)\s*=\s*([a-z]+)").expect("regex");
    let mut r: HashMap<&str, String> = HashMap::new();
    for part in parts {
        let Some(m) = method.captures(part.trim()) else { continue };
        let name = match m[1].to_lowercase().as_str() {
            "spf" => "spf",
            "dkim" => "dkim",
            _ => "dmarc",
        };
        // One passing DKIM signature is enough.
        if name == "dkim" && r.get("dkim").is_some_and(|v| v == "pass") {
            continue;
        }
        r.insert(name, m[2].to_lowercase());
    }
    let g = |k: &str| r.get(k).cloned().unwrap_or_default();
    json!({ "server": server, "spf": g("spf"), "dkim": g("dkim"), "dmarc": g("dmarc") })
}

/// 'pass', 'fail' or '' (nothing to say).
pub fn verdict_of(r: &Value) -> &'static str {
    let (spf, dkim, dmarc) = (r["spf"].as_str().unwrap_or(""), r["dkim"].as_str().unwrap_or(""), r["dmarc"].as_str().unwrap_or(""));
    if dmarc == "pass" {
        return "pass";
    }
    if ["fail", "quarantine", "reject"].contains(&dmarc) {
        return "fail";
    }
    if dmarc.is_empty() && dkim == "pass" {
        return "pass";
    }
    if (spf == "fail" || dkim == "fail") && dkim != "pass" {
        return "fail";
    }
    ""
}

/// The verdict of the topmost Authentication-Results header (the one the
/// own provider added), or null.
pub fn sender_check(headers: &[(String, String)]) -> Value {
    let Some((_, v)) = headers.iter().find(|(k, _)| k == "authentication-results") else { return Value::Null };
    let mut r = parse_auth_results(v);
    r["verdict"] = json!(verdict_of(&r));
    r
}

/* ------------------------------------------------------------------ */
/* Look-alike domains                                                  */
/* ------------------------------------------------------------------ */

/// Letters of other scripts that look like Latin ones.
fn confusable(c: char) -> char {
    match c {
        'а' | 'α' => 'a',
        'е' | 'ε' => 'e',
        'о' | 'ο' => 'o',
        'р' | 'ρ' => 'p',
        'с' => 'c',
        'у' => 'y',
        'х' | 'χ' => 'x',
        'і' | 'ι' | 'ı' => 'i',
        'ј' => 'j',
        'ѕ' => 's',
        'ԁ' => 'd',
        'ԛ' => 'q',
        'ԝ' => 'w',
        'һ' => 'h',
        'ӏ' | 'ł' | 'ǀ' | 'ℓ' | 'ꞁ' | 'ⅼ' => 'l',
        'ɡ' => 'g',
        'ո' | 'η' => 'n',
        'ս' | 'υ' | 'μ' => 'u',
        'ν' => 'v',
        'κ' => 'k',
        'τ' => 't',
        'β' => 'b',
        other => other,
    }
}

/// What a name looks like: accents removed, look-alike letters and
/// letter groups ("rn" → "m", "0" → "o", …) replaced.
pub fn skeleton(name: &str) -> String {
    let s: String = name.nfkd().filter(|c| !('\u{300}'..='\u{36f}').contains(c)).collect::<String>().to_lowercase();
    let s: String = s.chars().map(confusable).collect();
    s.replace("rn", "m")
        .replace("vv", "w")
        .replace("cl", "d")
        .replace('0', "o")
        .chars()
        .map(|c| if matches!(c, '1' | 'i' | '|') { 'l' } else if c == '5' { 's' } else { c })
        .filter(|c| !matches!(c, '-' | '_' | '.'))
        .collect()
}

/// Damerau-Levenshtein distance (max+1 when clearly bigger).
pub fn distance(a: &str, b: &str, max: usize) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > max {
        return max + 1;
    }
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

struct Domain {
    name: String,
    tld: String,
    base: String,
    labels: Vec<String>,
}

/// "mail.example.co.uk" → name "example", tld "co.uk".
fn split_domain(domain: &str) -> Option<Domain> {
    let labels: Vec<String> = domain.to_lowercase().trim_end_matches('.').split('.').filter(|l| !l.is_empty()).map(str::to_string).collect();
    if labels.len() < 2 {
        return None;
    }
    const SECOND: [&str; 14] = ["co", "com", "net", "org", "gov", "edu", "ac", "or", "ne", "go", "gv", "ltd", "plc", "nhs"];
    let l = labels.len();
    let n = if l >= 3 && labels[l - 1].chars().count() == 2 && (SECOND.contains(&labels[l - 2].as_str()) || labels[l - 2] == "sch") { 2 } else { 1 };
    let tld = labels[l - n..].join(".");
    let name = labels[l - n - 1].clone();
    Some(Domain { base: format!("{name}.{tld}"), name, tld, labels })
}

const FREEMAIL: [&str; 59] = [
    "gmail", "googlemail", "gmx", "web", "outlook", "hotmail", "live", "msn", "yahoo", "ymail", "icloud", "me", "mac", "aol", "proton",
    "protonmail", "pm", "posteo", "mailbox", "t-online", "freenet", "arcor", "yandex", "mail", "zoho", "fastmail", "tutanota", "tuta",
    "tutamail", "gmx-topmail", "online", "orange", "free", "libero", "virgilio", "seznam", "centrum", "wp", "o2", "interia", "onet",
    "laposte", "sfr", "telenet", "ziggo", "kpnmail", "bluewin", "hispeed", "a1", "chello", "gmx-net", "mailde", "webde", "freemail",
    "email", "inbox", "rocketmail", "outlookde", "hotmailde",
];

/// Punycode labels shown as Unicode ("xn--pple-43d.com" → "аpple.com").
pub fn unicode_domain(domain: &str) -> String {
    let d = domain.trim().to_lowercase();
    let d = d.trim_end_matches('.');
    if d.is_empty() {
        return String::new();
    }
    let (u, r) = idna::domain_to_unicode(d);
    if r.is_ok() && !u.is_empty() { u } else { d.to_string() }
}

/// Does `domain` imitate one of the `known` ones? { domain, similar, reason }.
pub fn lookalike(domain: &str, known: &HashSet<String>) -> Value {
    let d = unicode_domain(domain);
    let Some(sender) = split_domain(&d) else { return Value::Null };
    let mut bases: HashMap<String, Domain> = HashMap::new();
    for k in known {
        if let Some(p) = split_domain(&unicode_domain(k)) {
            bases.insert(p.base.clone(), p);
        }
    }
    if bases.contains_key(&sender.base) {
        return Value::Null;
    }
    let sk = skeleton(&sender.name);
    let rank = |r: &str| match r {
        "homoglyph" => 0,
        "contains" => 1,
        "typo" => 2,
        _ => 3,
    };
    let mut best: Option<(&'static str, String)> = None;
    let mut consider = |reason: &'static str, similar: &str| {
        if best.as_ref().is_none_or(|(r, _)| rank(reason) < rank(r)) {
            best = Some((reason, similar.to_string()));
        }
    };
    let mut sorted: Vec<&Domain> = bases.values().collect();
    sorted.sort_by(|a, b| a.base.cmp(&b.base));
    for k in sorted {
        let klen = k.name.chars().count();
        if klen < 3 {
            continue;
        }
        let free = FREEMAIL.contains(&k.name.as_str());
        if sender.name != k.name && sk == skeleton(&k.name) && sk.chars().count() >= 3 {
            consider("homoglyph", &k.base);
            continue;
        }
        if !free && klen >= 4 {
            let flat = sender.labels.join(".");
            let glued = format!("{}{}", k.name, k.tld.replace('.', ""));
            let hidden = flat.contains(&format!("{}.", k.base))
                || flat.contains(&format!("{}-", k.base))
                || sender.labels[..sender.labels.len() - 1].iter().any(|l| {
                    *l != k.name && (l.starts_with(&format!("{}-", k.name)) || l.ends_with(&format!("-{}", k.name)) || *l == glued)
                });
            if hidden {
                consider("contains", &k.base);
                continue;
            }
        }
        if sender.name != k.name && klen >= 5 {
            let allowed = if klen >= 10 { 2 } else { 1 };
            if distance(&sender.name, &k.name, allowed) <= allowed {
                consider("typo", &k.base);
                continue;
            }
        }
        if !free && sender.name == k.name && sender.tld != k.tld && klen >= 4 {
            consider("tld", &k.base);
        }
    }
    best.map_or(Value::Null, |(reason, similar)| json!({ "domain": d, "similar": similar, "reason": reason }))
}

/* ------------------------------------------------------------------ */
/* Dangerous attachments                                               */
/* ------------------------------------------------------------------ */

const EXECUTABLE: &[&str] = &[
    "exe", "com", "scr", "pif", "cpl", "msi", "msp", "mst", "msix", "msixbundle", "appx", "appxbundle", "dll", "sys", "ocx", "drv",
    "application", "appref-ms", "gadget", "xbap", "vxd", "diagcab", "msh", "msh1", "msh2", "mshxml", "msh1xml", "msh2xml", "bat", "cmd", "vb",
    "vbs", "vbe", "js", "jse", "wsf", "wsh", "ws", "wsc", "hta", "ps1", "ps1xml", "ps2", "ps2xml", "psc1", "psc2", "psm1", "psd1", "lnk",
    "url", "scf", "inf", "ins", "isp", "reg", "msc", "chm", "hlp", "sct", "shb", "shs", "jar", "jnlp", "settingcontent-ms", "library-ms",
    "search-ms", "searchconnector-ms", "xll", "ade", "adp", "mde", "mda", "accde", "mdb", "mdw", "mam", "maq", "mar", "mas", "mat", "mav",
    "maw", "pcd", "prf", "prg", "grp", "hpj", "its", "mcf", "plg", "vsmacros", "vsw", "website", "wiz", "app", "command", "tool", "pkg",
    "mpkg", "scpt", "scptd", "applescript", "workflow", "action", "terminal", "webloc", "inetloc", "sh", "bash", "zsh", "csh", "ksh",
    "run", "elf", "appimage", "desktop", "deb", "rpm", "flatpakref", "snap", "apk", "xapk", "py", "pyc", "pyw", "pl", "rb", "php", "lua",
    "ipa",
];
const MACRO: &[&str] = &["docm", "dotm", "xlsm", "xltm", "xlam", "xla", "xlsb", "pptm", "potm", "ppam", "ppsm", "sldm", "ppa", "wbk", "xlm"];
const LEGACY_OFFICE: &[&str] = &["doc", "dot", "xls", "xlt", "ppt", "pot", "pps", "rtf"];
const OOXML: &[&str] = &["docx", "dotx", "xlsx", "xltx", "pptx", "potx", "ppsx"];
const CONTAINER: &[&str] = &["iso", "img", "vhd", "vhdx", "dmg", "udf", "one", "onepkg", "cab"];
const PAGE: &[&str] = &["htm", "html", "xhtml", "shtml", "mht", "mhtml", "svg", "svgz", "xht"];
const ARCHIVE: &[&str] = &["zip", "rar", "7z", "gz", "tgz", "bz2", "xz", "tar", "z", "lzh", "ace", "arj"];
const DECOY: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "rtf", "txt", "csv", "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff",
    "heic", "mp3", "mp4", "mov", "avi", "wav", "zip", "eml", "msg", "htm", "html", "xml", "json",
];

/// Characters that turn the reading direction ("invoice" + U+202E + "fdp.exe").
fn has_bidi(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{61c}'))
}

/// Extensions of a file name, in order ("a.pdf.exe" → ["pdf", "exe"]).
pub fn extensions(name: &str) -> Vec<String> {
    let clean = name.to_lowercase();
    let clean = clean.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    let parts: Vec<&str> = clean.split('.').collect();
    if parts.len() > 1 { parts[1..].iter().map(|p| p.trim().to_string()).collect() } else { Vec::new() }
}

fn program_kind(b: &[u8]) -> &'static str {
    if b.len() < 4 {
        return "";
    }
    if b[0] == 0x4d && b[1] == 0x5a {
        return "pe";
    }
    if b[..4] == [0x7f, 0x45, 0x4c, 0x46] {
        return "elf";
    }
    let magic = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    if [0xfeedface, 0xfeedfacf, 0xcefaedfe, 0xcffaedfe, 0xcafebabe].contains(&magic) {
        return "macho";
    }
    if b[0] == b'#' && b[1] == b'!' {
        return "script";
    }
    ""
}

fn is_zip(b: &[u8]) -> bool {
    b.len() > 4 && b[0] == 0x50 && b[1] == 0x4b && matches!(b[2], 3 | 5 | 7)
}

/// Names in a ZIP's central directory and whether any is encrypted.
fn zip_entries(b: &[u8]) -> Option<(Vec<String>, bool)> {
    if !is_zip(b) {
        return None;
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as usize;
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
    let mut names = Vec::new();
    let mut encrypted = false;
    if b.len() < 22 {
        return Some((names, encrypted));
    }
    let start = b.len().saturating_sub(65557);
    let Some(eocd) = (start..=b.len() - 22).rev().find(|&i| u32_at(i) == 0x0605_4b50) else { return Some((names, encrypted)) };
    let mut pos = u32_at(eocd + 16);
    let count = u16_at(eocd + 10).min(2000);
    for _ in 0..count {
        if pos + 46 > b.len() || u32_at(pos) != 0x0201_4b50 {
            break;
        }
        let flags = u16_at(pos + 8);
        let (nl, el, cl) = (u16_at(pos + 28), u16_at(pos + 30), u16_at(pos + 32));
        if flags & 1 != 0 {
            encrypted = true;
        }
        let raw = &b[pos + 46..(pos + 46 + nl).min(b.len())];
        names.push(if flags & 0x800 != 0 { String::from_utf8_lossy(raw).into_owned() } else { raw.iter().map(|&c| c as char).collect() });
        pos += 46 + nl + el + cl;
    }
    Some((names, encrypted))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn ole_has_macros(b: &[u8]) -> bool {
    if b.len() < 8 || b[..4] != [0xd0, 0xcf, 0x11, 0xe0] {
        return false;
    }
    let hay = &b[..b.len().min(20 * 1024 * 1024)];
    contains(hay, &utf16le("_VBA_PROJECT")) || contains(hay, &utf16le("Macros"))
}

/// { level: 'danger'|'warn', reason, detail? } or null.
pub fn assess(filename: &str, content: &[u8], content_type: &str) -> Value {
    let exts = extensions(filename);
    let ext = exts.last().cloned().unwrap_or_default();
    let has = |set: &[&str], e: &str| set.contains(&e);
    if has_bidi(filename) {
        return json!({ "level": "danger", "reason": "bidi" });
    }
    if has(EXECUTABLE, &ext) {
        let padded = regex::Regex::new(r"(?i)\s{3,}\.[a-z0-9-]+$").expect("regex").is_match(filename);
        if (exts.len() > 1 && has(DECOY, &exts[exts.len() - 2])) || padded {
            return json!({ "level": "danger", "reason": "doubleExt", "detail": ext });
        }
        return json!({ "level": "danger", "reason": "executable", "detail": ext });
    }
    let kind = program_kind(content);
    if !kind.is_empty() && kind != "script" {
        return json!({ "level": "danger", "reason": "disguised", "detail": kind });
    }
    let ct = content_type.to_lowercase();
    if [
        "application/x-msdownload", "application/x-msdos-program", "application/x-ms-installer", "application/x-executable",
        "application/x-sh", "application/x-msi", "application/vnd.microsoft.portable-executable",
    ]
    .contains(&ct.as_str())
    {
        return json!({ "level": "danger", "reason": "disguised", "detail": content_type });
    }
    if has(ARCHIVE, &ext) || is_zip(content) {
        if let Some((names, encrypted)) = zip_entries(content) {
            let bad = names.iter().find(|n| {
                let e = extensions(n.rsplit('/').next().unwrap_or_default());
                let last = e.last().map(String::as_str).unwrap_or("");
                has(EXECUTABLE, last) || has(MACRO, last) || has(CONTAINER, last) || has_bidi(n)
            });
            if has(OOXML, &ext) || has(MACRO, &ext) {
                if names.iter().any(|n| n.to_lowercase().rsplit('/').next() == Some("vbaproject.bin")) {
                    return json!({ "level": "warn", "reason": "macro" });
                }
            } else if let Some(bad) = bad {
                return json!({ "level": "danger", "reason": "archiveExec", "detail": bad.rsplit('/').next().unwrap_or_default() });
            } else if encrypted {
                return json!({ "level": "warn", "reason": "encryptedArchive" });
            }
        }
    }
    if has(MACRO, &ext) || (has(LEGACY_OFFICE, &ext) && ole_has_macros(content)) {
        return json!({ "level": "warn", "reason": "macro" });
    }
    if has(CONTAINER, &ext) {
        return json!({ "level": "warn", "reason": "container", "detail": ext });
    }
    if has(PAGE, &ext) || ct == "text/html" {
        return json!({ "level": "warn", "reason": "page" });
    }
    Value::Null
}

/// Mark a saved attachment as downloaded from the internet, so Windows
/// (Mark of the Web) and macOS (quarantine) warn before opening it.
pub fn mark_downloaded(file: &std::path::Path) {
    #[cfg(windows)]
    {
        let mut ads = file.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let _ = std::fs::write(ads, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let value = format!("0081;{:x};Mails;", crate::json::now_ms() / 1000);
        let _ = std::process::Command::new("/usr/bin/xattr").arg("-w").arg("com.apple.quarantine").arg(value).arg(file).spawn();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = file;
}

/* ------------------------------------------------------------------ */
/* Unsubscribing                                                       */
/* ------------------------------------------------------------------ */

/// The ways to unsubscribe: { oneClick, mailto, web } (null when none).
pub fn unsubscribe_of(headers: &[(String, String)]) -> Value {
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.replace(['\r', '\n'], " ")).unwrap_or_default();
    let list = get("list-unsubscribe");
    if list.is_empty() {
        return Value::Null;
    }
    let urls: Vec<String> = regex::Regex::new(r"<\s*([^>]+?)\s*>")
        .expect("regex")
        .captures_iter(&list)
        .map(|c| c[1].split_whitespace().collect::<String>())
        .collect();
    let valid = |u: &str| url::Url::parse(u).is_ok_and(|x| x.username().is_empty() && x.password().is_none());
    let https = urls.iter().find(|u| u.to_lowercase().starts_with("https://") && valid(u)).cloned();
    let web = https.clone().or_else(|| urls.iter().find(|u| u.to_lowercase().starts_with("http://") && valid(u)).cloned());
    let mailto_re = regex::Regex::new(r"(?i)^mailto:[^@\s]+@[^@\s]+").expect("regex");
    let mailto = urls.iter().find(|u| mailto_re.is_match(u)).cloned();
    let post = regex::Regex::new(r"(?i)List-Unsubscribe\s*=\s*One-Click").expect("regex").is_match(&get("list-unsubscribe-post"));
    let one_click = if post { https } else { None };
    if one_click.is_none() && mailto.is_none() && web.is_none() {
        return Value::Null;
    }
    json!({ "oneClick": one_click, "mailto": mailto, "web": web })
}

/// 'oneClick' | 'mailto' | 'web' | ''.
pub fn unsubscribe_kind(info: &Value) -> &'static str {
    if info.is_null() {
        ""
    } else if !info["oneClick"].is_null() {
        "oneClick"
    } else if !info["mailto"].is_null() {
        "mailto"
    } else {
        "web"
    }
}

/// A key for "this newsletter" (List-Id, else the sender).
pub fn list_key(headers: &[(String, String)], from: &str) -> String {
    if let Some((_, v)) = headers.iter().find(|(k, _)| k == "list-id") {
        let v = v.trim();
        let id = regex::Regex::new(r"<\s*([^>]+?)\s*>").expect("regex").captures(v).map_or(v.to_string(), |c| c[1].to_string());
        let id = id.trim().to_lowercase();
        if !id.is_empty() {
            return crate::json::truncate(&format!("list:{id}"), 300);
        }
    }
    let from = from.trim().to_lowercase();
    if from.is_empty() { String::new() } else { crate::json::truncate(&format!("from:{from}"), 300) }
}

/// (to, subject, text) of an unsubscribe mailto: URL.
pub fn parse_mailto(u: &str) -> (String, String, String) {
    let rest = &u["mailto:".len().min(u.len())..];
    let (addr, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut subject = String::new();
    let mut body = String::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        match k.to_lowercase().as_str() {
            "subject" if subject.is_empty() => subject = v.into_owned(),
            "body" if body.is_empty() => body = v.into_owned(),
            _ => {}
        }
    }
    let or = |s: String| if s.is_empty() { "unsubscribe".to_string() } else { s };
    (crate::api::percent_decode(addr), or(subject), or(body))
}

/// RFC 8058 one-click unsubscribe: a POST without cookies.
pub async fn one_click(url: &str) -> crate::error::ApiResult<()> {
    let res = crate::net::client()
        .post(url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("List-Unsubscribe=One-Click")
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| crate::error::ApiError::new(format!("The list could not be reached ({e})."), "UNSUBSCRIBE_FAILED").var("detail", e.to_string()))?;
    if !res.status().is_success() {
        let s = res.status().as_u16();
        return Err(crate::error::ApiError::new(format!("The list answered with HTTP {s}."), "UNSUBSCRIBE_FAILED").var("detail", format!("HTTP {s}")));
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* Read receipts                                                       */
/* ------------------------------------------------------------------ */

/// The address of a Disposition-Notification-To value.
pub fn receipt_address(value: &str) -> String {
    let text = value.replace(['\r', '\n'], " ");
    let text = text.trim();
    regex::Regex::new(r"<([^<>\s]+@[^<>\s]+)>")
        .expect("regex")
        .captures(text)
        .or_else(|| regex::Regex::new(r#"([^\s<>,;"]+@[^\s<>,;"]+)"#).expect("regex").captures(text))
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

fn encode_word(text: &str) -> String {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        text.to_string()
    } else {
        format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(text))
    }
}

/// A read receipt (multipart/report, RFC 8098).
pub fn build_receipt(from: &super::mime::Addr, to: &str, subject: &str, message_id: &str, header_text: &str, text: &str, prefix: &str) -> Vec<u8> {
    let clean = |s: &str| s.replace(['\r', '\n'], " ").trim().to_string();
    let boundary = format!("----=_Mails_MDN_{}", uuid::Uuid::new_v4());
    let addr = clean(&from.address);
    let from_header = if from.name.is_empty() { addr.clone() } else { format!("{} <{addr}>", encode_word(&clean(&from.name))) };
    let domain = addr.rsplit_once('@').map_or("mails.invalid", |(_, d)| d);
    let crlf = |s: &str| s.replace("\r\n", "\n").replace('\n', "\r\n");
    let mid = clean(message_id);
    let mut head = vec![
        format!("From: {from_header}"),
        format!("To: <{}>", clean(to)),
        format!("Subject: {}", encode_word(format!("{} {}", clean(prefix), clean(subject)).trim())),
        format!("Date: {}", chrono::Utc::now().format("%a, %d %b %Y %H:%M:%S +0000")),
        format!("Message-ID: <{}@{domain}>", uuid::Uuid::new_v4()),
    ];
    if !mid.is_empty() {
        head.push(format!("In-Reply-To: {mid}"));
        head.push(format!("References: {mid}"));
    }
    head.extend([
        "MIME-Version: 1.0".to_string(),
        "Auto-Submitted: auto-replied".to_string(),
        format!("Content-Type: multipart/report; report-type=disposition-notification; boundary=\"{boundary}\""),
    ]);
    let mut report = vec!["Reporting-UA: AUTEVICO Bureau Mails".to_string(), format!("Final-Recipient: rfc822; {addr}")];
    if !mid.is_empty() {
        report.push(format!("Original-Message-ID: {mid}"));
    }
    report.push("Disposition: manual-action/MDN-sent-manually; displayed".into());
    let b64 = base64::engine::general_purpose::STANDARD.encode(crlf(text));
    let wrapped: Vec<&str> = b64.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    let body = [
        format!("--{boundary}"),
        "Content-Type: text/plain; charset=UTF-8".into(),
        "Content-Transfer-Encoding: base64".into(),
        String::new(),
        wrapped.join("\r\n"),
        format!("--{boundary}"),
        "Content-Type: message/disposition-notification".into(),
        String::new(),
        report.join("\r\n"),
        format!("--{boundary}"),
        "Content-Type: text/rfc822-headers".into(),
        String::new(),
        crlf(header_text.trim()),
        format!("--{boundary}--"),
        String::new(),
    ]
    .join("\r\n");
    format!("{}\r\n\r\n{body}", head.join("\r\n")).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks() {
        let r = parse_auth_results("mx.example.com; spf=pass smtp.mailfrom=a.org; dkim=fail (bad sig); dkim=pass; dmarc=pass");
        assert_eq!(r["dkim"], "pass");
        assert_eq!(verdict_of(&r), "pass");
        let known: HashSet<String> = ["paypal.com", "example-bank.de", "gmail.com"].iter().map(|s| s.to_string()).collect();
        assert_eq!(lookalike("paypa1.com", &known)["reason"], "homoglyph");
        assert_eq!(lookalike("example-bank.de.evil.net", &known)["reason"], "contains");
        assert_eq!(lookalike("example-bnak.de", &known)["reason"], "typo");
        assert_eq!(lookalike("example-bank.com", &known)["reason"], "tld");
        assert!(lookalike("gmail.com", &known).is_null());
        assert_eq!(lookalike("xn--pypal-4ve.com", &known)["reason"], "homoglyph");
        assert_eq!(assess("invoice.pdf.exe", b"", "")["reason"], "doubleExt");
        assert_eq!(assess("photo.jpg", b"MZ\x90\x00", "")["reason"], "disguised");
        assert!(assess("report.pdf", b"%PDF-1.7", "application/pdf").is_null());
        let h = vec![
            ("list-unsubscribe".to_string(), "<mailto:off@list.org?subject=stop>, <https://list.org/u?x=1>".to_string()),
            ("list-unsubscribe-post".to_string(), "List-Unsubscribe=One-Click".to_string()),
        ];
        let u = unsubscribe_of(&h);
        assert_eq!(u["oneClick"], "https://list.org/u?x=1");
        assert_eq!(parse_mailto(u["mailto"].as_str().unwrap()), ("off@list.org".into(), "stop".into(), "unsubscribe".into()));
        assert_eq!(receipt_address("Anna <anna@example.org>"), "anna@example.org");
    }
}
