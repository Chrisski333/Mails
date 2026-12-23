//! Importing and exporting messages, and taking over Thunderbird accounts.
//!
//! * Import: .eml, .emlx (Apple Mail), mbox files (also Thunderbird's
//!   files without extension) and folders of them (Apple Mail exports) go
//!   into a folder of an account.
//! * Export: a folder as one mbox file, or a whole account as a directory
//!   of mbox files that keeps the folder tree; the Outlook format (.pst)
//!   is written by `pst::write` through the same `Sink` interface.
//! * Thunderbird: the profiles on this computer and the accounts in their
//!   prefs.js (servers, names; no passwords).

use crate::error::{ApiError, ApiResult};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::AppHandle;

/* ------------------------------------------------------------------ */
/* mbox                                                                */
/* ------------------------------------------------------------------ */

/// The date of an mbox "From " line ("Mon Jan  2 15:04:05 2006", UTC).
pub fn mbox_date(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%a %b %e %H:%M:%S %Y").to_string()
}

/// One message as mbox entry (mboxrd: "From " lines in the text get a ">").
pub fn mbox_entry(raw: &[u8], from: &str, date_ms: i64) -> Vec<u8> {
    let from: String = from.chars().filter(|c| !c.is_whitespace()).collect();
    let mut out = format!("From {} {}\n", if from.is_empty() { "MAILER-DAEMON" } else { &from }, mbox_date(date_ms)).into_bytes();
    let text = raw.split(|&b| b == b'\n').map(|l| l.strip_suffix(b"\r").unwrap_or(l)).collect::<Vec<_>>();
    let n = text.len();
    for (i, line) in text.into_iter().enumerate() {
        if i == n - 1 && line.is_empty() {
            break;
        }
        let quoted = line.iter().position(|&b| b != b'>').is_some_and(|p| line[p..].starts_with(b"From "));
        if quoted {
            out.push(b'>');
        }
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.push(b'\n');
    out
}

/// The messages of an mbox file.
pub fn parse_mbox(buf: &[u8]) -> Vec<Vec<u8>> {
    let sep = regex::bytes::Regex::new(r"^From \S+ +\w{3} \w{3} [ \d]?\d \d\d:\d\d").expect("regex");
    // Line starts.
    let mut lines = vec![0usize];
    lines.extend(buf.iter().enumerate().filter(|&(_, &b)| b == b'\n').map(|(i, _)| i + 1).filter(|&i| i < buf.len()));
    let mut starts = Vec::new();
    for (k, &at) in lines.iter().enumerate() {
        if !buf[at..].starts_with(b"From ") {
            continue;
        }
        let after_blank = k > 0 && {
            let prev = &buf[lines[k - 1]..at];
            prev == b"\n" || prev == b"\r\n"
        };
        if at == 0 || after_blank || sep.is_match(&buf[at..]) {
            let body = buf[at..].iter().position(|&b| b == b'\n').map_or(buf.len(), |p| at + p + 1);
            starts.push((at, body));
        }
    }
    let mut out = Vec::new();
    for (i, &(_, body)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(buf.len(), |s| s.0);
        let mut chunk = &buf[body.min(end)..end];
        while chunk.ends_with(b"\n\n") || chunk.ends_with(b"\r\n\r\n") || chunk.ends_with(b"\n\r\n") {
            chunk = &chunk[..chunk.len() - if chunk.ends_with(b"\r\n") { 2 } else { 1 }];
        }
        // Undo the quoting of "From " lines.
        let mut msg = Vec::with_capacity(chunk.len());
        for line in chunk.split_inclusive(|&b| b == b'\n') {
            let gt = line.iter().take_while(|&&b| b == b'>').count();
            if gt > 0 && line[gt..].starts_with(b"From ") {
                msg.extend_from_slice(&line[1..]);
            } else {
                msg.extend_from_slice(line);
            }
        }
        if msg.iter().any(|b| !b.is_ascii_whitespace()) {
            out.push(msg);
        }
    }
    out
}

/// The message of an .emlx file (length line, message, Apple's plist).
pub fn parse_emlx(buf: &[u8]) -> Vec<u8> {
    let Some(nl) = buf.iter().position(|&b| b == b'\n') else { return buf.to_vec() };
    match std::str::from_utf8(&buf[..nl]).ok().and_then(|s| s.trim().parse::<usize>().ok()) {
        Some(len) => buf[nl + 1..(nl + 1 + len).min(buf.len())].to_vec(),
        None => buf.to_vec(),
    }
}

fn ext_is(p: &Path, e: &str) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case(e))
}

/// The messages in a file or folder.
pub fn read_import(target: &Path) -> ApiResult<Vec<Vec<u8>>> {
    if target.is_dir() {
        let mbox = target.join("mbox");
        if mbox.is_file() {
            return Ok(parse_mbox(&std::fs::read(mbox)?));
        }
        let mut names: Vec<PathBuf> = std::fs::read_dir(target)?.flatten().map(|e| e.path()).collect();
        names.sort();
        let mut out = Vec::new();
        for p in names {
            let messages_dir = p.file_name().is_some_and(|n| n == "Messages") && p.is_dir();
            if ext_is(&p, "eml") || ext_is(&p, "emlx") || messages_dir {
                out.extend(read_import(&p)?);
            }
        }
        return Ok(out);
    }
    let buf = std::fs::read(target)?;
    Ok(if ext_is(target, "emlx") {
        vec![parse_emlx(&buf)]
    } else if ext_is(target, "eml") {
        vec![buf]
    } else if buf.starts_with(b"From ") {
        parse_mbox(&buf)
    } else {
        vec![buf]
    })
}

/// Paths that can be imported: folders, .eml/.emlx/.mbox and files
/// without extension (Thunderbird's "Inbox").
pub fn importable(p: &Path) -> bool {
    p.is_absolute() && (p.is_dir() || (p.is_file() && (ext_is(p, "eml") || ext_is(p, "emlx") || ext_is(p, "mbox") || p.extension().is_none())))
}

/// Import files into a folder; returns the number of messages.
pub async fn import_files(app: &AppHandle, id: &str, folder: &str, files: &[PathBuf], progress: &(dyn Fn(usize, usize) + Send + Sync)) -> ApiResult<usize> {
    let mut all = Vec::new();
    for f in files {
        let f = f.clone();
        all.extend(tokio::task::spawn_blocking(move || read_import(&f)).await.map_err(|e| ApiError::msg(e.to_string()))??);
    }
    let total = all.len();
    for (i, raw) in all.iter().enumerate() {
        super::service::append_raw(app, id, folder, raw, &json!({ "seen": true })).await?;
        progress(i + 1, total);
    }
    Ok(total)
}

/* ------------------------------------------------------------------ */
/* Export                                                              */
/* ------------------------------------------------------------------ */

/// Where exported messages go: an mbox file or an Outlook data file.
pub trait Sink: Send {
    /// A folder below `parent` (None: top); returns its handle.
    fn folder(&mut self, parent: Option<u64>, name: &str) -> ApiResult<u64>;
    /// One message into a folder (`folder` is ignored by mbox).
    fn write(&mut self, folder: Option<u64>, raw: &[u8], from: &str, date_ms: i64, flags: &Value) -> ApiResult<()>;
    /// Finish the file; `abort`: remove it.
    fn close(self: Box<Self>, abort: bool) -> ApiResult<()>;
}

pub struct Mbox {
    path: PathBuf,
    file: std::io::BufWriter<std::fs::File>,
}

impl Mbox {
    pub fn create(path: &Path) -> ApiResult<Self> {
        Ok(Self { path: path.to_path_buf(), file: std::io::BufWriter::new(std::fs::File::create(path)?) })
    }
}

impl Sink for Mbox {
    fn folder(&mut self, _parent: Option<u64>, _name: &str) -> ApiResult<u64> {
        Ok(0)
    }
    fn write(&mut self, _folder: Option<u64>, raw: &[u8], from: &str, date_ms: i64, _flags: &Value) -> ApiResult<()> {
        self.file.write_all(&mbox_entry(raw, from, date_ms))?;
        Ok(())
    }
    fn close(mut self: Box<Self>, abort: bool) -> ApiResult<()> {
        let r = self.file.flush();
        drop(self.file);
        if abort {
            let _ = std::fs::remove_file(&self.path);
        }
        r.map_err(Into::into)
    }
}

/// Set by "mail:exportCancel": the running export stops after the current message.
pub static CANCELLED: AtomicBool = AtomicBool::new(false);

pub struct Progress<'a> {
    pub done: usize,
    pub total: usize,
    pub report: &'a (dyn Fn(usize, usize) + Send + Sync),
}

fn cancelled() -> ApiError {
    ApiError::new("Export cancelled", "CANCELLED")
}

/// Copy every message of a folder into a sink.
pub async fn export_messages(app: &AppHandle, id: &str, folder: &str, sink: &mut dyn Sink, target: Option<u64>, p: &mut Progress<'_>) -> ApiResult<()> {
    let mut count = 0;
    for page in 0.. {
        let res = super::service::list_messages(app, id, folder, page, "").await?;
        let total = res["total"].as_u64().unwrap_or(0) as usize;
        if page == 0 {
            p.total += total;
        }
        let messages = res["messages"].as_array().cloned().unwrap_or_default();
        count += messages.len();
        for m in &messages {
            if CANCELLED.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            let raw = super::service::raw_message(app, id, folder, &m["uid"]).await?;
            let flags = json!({ "seen": crate::json::truthy(&m["seen"]), "flagged": crate::json::truthy(&m["flagged"]), "answered": crate::json::truthy(&m["answered"]), "draft": crate::json::truthy(&m["draft"]) });
            let date = super::mime::ms_from_iso(m["date"].as_str().unwrap_or_default());
            sink.write(target, &raw, m["from"]["address"].as_str().unwrap_or_default(), if date > 0 { date } else { crate::json::now_ms() }, &flags)?;
            p.done += 1;
            (p.report)(p.done, p.total);
        }
        if messages.is_empty() || count >= total {
            break;
        }
    }
    Ok(())
}

/// The names along a folder's path ("INBOX/Work" → ["INBOX", "Work"]).
fn segments(f: &Value) -> Vec<String> {
    let path = f["path"].as_str().unwrap_or_default();
    match f["delimiter"].as_str().filter(|d| !d.is_empty()) {
        Some(d) => path.split(d).filter(|s| !s.is_empty()).map(str::to_string).collect(),
        None => vec![path.to_string()],
    }
}

/// Export one folder into a file (mbox or pst). Returns the number of messages.
pub async fn export_folder(app: &AppHandle, id: &str, folder: &str, file: &Path, pst: bool, name: &str, report: &(dyn Fn(usize, usize) + Send + Sync)) -> ApiResult<usize> {
    CANCELLED.store(false, Ordering::SeqCst);
    let mut sink: Box<dyn Sink> = if pst { Box::new(super::pst::Writer::create(file, name)?) } else { Box::new(Mbox::create(file)?) };
    let mut p = Progress { done: 0, total: 0, report };
    let result = async {
        let target = if pst { Some(sink.folder(None, name)?) } else { None };
        export_messages(app, id, folder, sink.as_mut(), target, &mut p).await
    }
    .await;
    sink.close(result.is_err())?;
    result.map(|()| p.done)
}

/// Export a whole account: one .pst file, or a directory of mbox files.
pub async fn export_account(app: &AppHandle, id: &str, target: &Path, pst: bool, name: &str, report: &(dyn Fn(usize, usize) + Send + Sync)) -> ApiResult<usize> {
    CANCELLED.store(false, Ordering::SeqCst);
    let account = super::service::open(app, id)?;
    let label = [name, account["name"].as_str().unwrap_or_default(), account["email"].as_str().unwrap_or_default()].into_iter().find(|s| !s.is_empty()).unwrap_or("Mails").to_string();
    let folders = super::service::list_folders(app, id).await?;
    let folders: Vec<Value> = folders.into_iter().filter(|f| f["role"] != "virtual" && f["noselect"] != true).collect();
    let mut p = Progress { done: 0, total: 0, report };
    if pst {
        let mut sink: Box<dyn Sink> = Box::new(super::pst::Writer::create(target, &label)?);
        let names: std::collections::HashMap<String, String> = folders.iter().map(|f| (segments(f).join("\0"), f["name"].as_str().unwrap_or_default().to_string())).collect();
        let result = async {
            let top = sink.folder(None, &label)?;
            let mut ids: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
            for f in &folders {
                let parts = segments(f);
                // Folders for the path, creating missing parents.
                let mut parent = top;
                for i in 1..=parts.len() {
                    let key = parts[..i].join("\0");
                    parent = match ids.get(&key) {
                        Some(&x) => x,
                        None => {
                            let x = sink.folder(Some(parent), names.get(&key).map_or(&parts[i - 1], |n| n))?;
                            ids.insert(key, x);
                            x
                        }
                    };
                }
                export_messages(app, id, f["path"].as_str().unwrap_or_default(), sink.as_mut(), Some(parent), &mut p).await?;
            }
            Ok::<(), ApiError>(())
        }
        .await;
        sink.close(result.is_err())?;
        result?;
    } else {
        let dir = target.join(crate::files::safe_file_name_or(&label, "Mails"));
        for f in &folders {
            let parts: Vec<String> = segments(f).iter().map(|s| crate::files::safe_file_name_or(s, "folder")).collect();
            let mut file = dir.clone();
            for part in &parts[..parts.len().saturating_sub(1)] {
                file.push(part);
            }
            file.push(format!("{}.mbox", parts.last().cloned().unwrap_or_else(|| "folder".into())));
            std::fs::create_dir_all(file.parent().expect("parent"))?;
            let mut sink: Box<dyn Sink> = Box::new(Mbox::create(&file)?);
            let r = export_messages(app, id, f["path"].as_str().unwrap_or_default(), sink.as_mut(), None, &mut p).await;
            sink.close(r.is_err())?;
            r?;
        }
    }
    Ok(p.done)
}

/* ------------------------------------------------------------------ */
/* Thunderbird                                                         */
/* ------------------------------------------------------------------ */

fn thunderbird_roots() -> Vec<PathBuf> {
    let Some(home) = dirs_home() else { return Vec::new() };
    if cfg!(windows) {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Roaming"));
        vec![appdata.join("Thunderbird")]
    } else if cfg!(target_os = "macos") {
        vec![home.join("Library").join("Thunderbird")]
    } else {
        vec![
            home.join(".thunderbird"),
            home.join(".var/app/org.mozilla.Thunderbird/.thunderbird"), // Flatpak
            home.join("snap/thunderbird/common/.thunderbird"),          // Snap
        ]
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// The Thunderbird profiles on this computer: [{ name, path }].
pub fn thunderbird_profiles() -> Vec<Value> {
    let mut found: Vec<Value> = Vec::new();
    for root in thunderbird_roots() {
        let Ok(ini) = std::fs::read_to_string(root.join("profiles.ini")) else { continue };
        let mut section: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let flush = |section: &mut std::collections::HashMap<String, String>, found: &mut Vec<Value>| {
            if let Some(p) = section.get("Path") {
                let path = if section.get("IsRelative").map(String::as_str) == Some("0") { PathBuf::from(p) } else { root.join(p) };
                let shown = path.to_string_lossy().into_owned();
                if path.join("prefs.js").is_file() && !found.iter().any(|f| f["path"] == shown) {
                    let name = section.get("Name").cloned().unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                    found.push(json!({ "name": name, "path": shown }));
                }
            }
            section.clear();
        };
        for line in ini.lines() {
            if line.starts_with('[') {
                flush(&mut section, &mut found);
            }
            if let Some((k, v)) = line.split_once('=') {
                section.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        flush(&mut section, &mut found);
    }
    found
}

fn parse_prefs(text: &str) -> std::collections::HashMap<String, Value> {
    let re = regex::Regex::new(r#"user_pref\("([^"]+)",\s*("(?:[^"\\]|\\.)*"|true|false|-?\d+)\);"#).expect("regex");
    re.captures_iter(text)
        .map(|m| {
            let v = &m[2];
            let value = if v.starts_with('"') {
                serde_json::from_str(v).unwrap_or_else(|_| json!(v.trim_matches('"')))
            } else if v == "true" || v == "false" {
                json!(v == "true")
            } else {
                json!(v.parse::<i64>().unwrap_or(0))
            };
            (m[1].to_string(), value)
        })
        .collect()
}

/// Account settings in a prefs.js (IMAP and POP3 only; no passwords).
pub fn thunderbird_accounts(prefs: &str) -> Vec<Value> {
    let p = parse_prefs(prefs);
    let get = |k: &str| -> String {
        match p.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(v) => v.to_string(),
            None => String::new(),
        }
    };
    let num = |k: &str, d: i64| p.get(k).and_then(Value::as_i64).unwrap_or(d);
    let mut out = Vec::new();
    for acc in get("mail.accountmanager.accounts").split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let server = get(&format!("mail.account.{acc}.server"));
        let kind = get(&format!("mail.server.{server}.type"));
        if kind != "imap" && kind != "pop3" {
            continue; // "Local Folders", news, RSS
        }
        let identity = get(&format!("mail.account.{acc}.identities")).split(',').next().unwrap_or_default().to_string();
        let user = get(&format!("mail.server.{server}.userName"));
        let email = Some(get(&format!("mail.identity.{identity}.useremail"))).filter(|e| !e.is_empty()).unwrap_or_else(|| user.clone());
        let smtp = Some(get(&format!("mail.identity.{identity}.smtpServer"))).filter(|s| !s.is_empty()).unwrap_or_else(|| get("mail.smtpservers").split(',').next().unwrap_or_default().to_string());
        let imap = kind == "imap";
        let socket = num(&format!("mail.server.{server}.socketType"), if imap { 3 } else { 0 });
        let try_ssl = num(&format!("mail.smtpserver.{smtp}.try_ssl"), 0);
        let smtp_port = Some(num(&format!("mail.smtpserver.{smtp}.port"), 0)).filter(|p| *p > 0).unwrap_or(if try_ssl == 3 { 465 } else { 587 });
        let port = Some(num(&format!("mail.server.{server}.port"), 0)).filter(|p| *p > 0).unwrap_or(match (imap, socket == 3) {
            (true, true) => 993,
            (true, false) => 143,
            (false, true) => 995,
            (false, false) => 110,
        });
        let label = get(&format!("mail.server.{server}.name"));
        out.push(json!({
            "label": if label.is_empty() { email.clone() } else { label },
            "name": get(&format!("mail.identity.{identity}.fullName")),
            "email": email.clone(), "username": if user.is_empty() { email } else { user },
            "protocol": kind, "oauth": num(&format!("mail.server.{server}.authMethod"), 0) == 10,
            "incoming": { "host": get(&format!("mail.server.{server}.hostname")), "port": port, "secure": socket == 3 },
            "smtp": { "host": get(&format!("mail.smtpserver.{smtp}.hostname")), "port": smtp_port, "secure": try_ssl == 3 || smtp_port == 465 },
        }));
    }
    out
}

/// Add the accounts of a Thunderbird profile (known ones are skipped).
pub fn import_thunderbird(app: &AppHandle, profile: &Path) -> ApiResult<usize> {
    let prefs = std::fs::read_to_string(profile.join("prefs.js")).map_err(|_| ApiError::new("No Thunderbird profile", "NO_PROFILE"))?;
    let store = super::service::store(app)?;
    let known: std::collections::HashSet<String> = store
        .list_accounts()
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| format!("{}|{}", a["email"].as_str().unwrap_or_default(), a["incoming"]["host"].as_str().unwrap_or_default()).to_lowercase())
        .collect();
    let presets = crate::providers::list();
    let mut added = 0;
    for d in thunderbird_accounts(&prefs) {
        let (email, host) = (d["email"].as_str().unwrap_or_default(), d["incoming"]["host"].as_str().unwrap_or_default());
        if email.is_empty() || host.is_empty() || known.contains(&format!("{email}|{host}").to_lowercase()) {
            continue;
        }
        // Known providers keep their preset; everything else is generic.
        let guess = crate::providers::guess(email);
        let provider = if d["protocol"] == "pop3" {
            "pop3".to_string()
        } else {
            guess.as_str().filter(|g| *g != "pop3" && presets[*g].is_object()).unwrap_or("imap").to_string()
        };
        let oauth_provider = presets[&provider]["oauthProvider"].as_str().unwrap_or_default();
        store.save_account(&json!({
            "label": d["label"], "name": d["name"], "email": email, "username": d["username"], "provider": provider, "protocol": d["protocol"],
            "incoming": d["incoming"], "smtp": d["smtp"], "authType": if d["oauth"] == true && !oauth_provider.is_empty() { "oauth2" } else { "password" },
            "oauthProvider": oauth_provider, "imported": true,
        }))?;
        added += 1;
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mbox_round_trip() {
        let a = b"Subject: A\r\n\r\nHello\r\nFrom here\r\n>From there\r\n".to_vec();
        let b = b"Subject: B\n\nSecond\n".to_vec();
        let mut file = mbox_entry(&a, "x@y.z", 0);
        file.extend(mbox_entry(&b, "", 86_400_000));
        assert!(file.starts_with(b"From x@y.z Thu Jan  1 00:00:00 1970\n"));
        let back = parse_mbox(&file);
        assert_eq!(back.len(), 2);
        assert_eq!(back[0], b"Subject: A\n\nHello\nFrom here\n>From there\n");
        assert_eq!(back[1], b"Subject: B\n\nSecond\n");
        assert_eq!(parse_emlx(b"5\nabcdefg<plist>"), b"abcde");
    }

    #[test]
    fn thunderbird() {
        let prefs = r#"user_pref("mail.accountmanager.accounts", "account1,account2");
user_pref("mail.account.account1.server", "server1");
user_pref("mail.account.account1.identities", "id1");
user_pref("mail.server.server1.type", "imap");
user_pref("mail.server.server1.hostname", "imap.example.org");
user_pref("mail.server.server1.userName", "anna");
user_pref("mail.identity.id1.useremail", "anna@example.org");
user_pref("mail.identity.id1.fullName", "Anna \"A\"");
user_pref("mail.identity.id1.smtpServer", "smtp1");
user_pref("mail.smtpserver.smtp1.hostname", "smtp.example.org");
user_pref("mail.smtpserver.smtp1.try_ssl", 3);
user_pref("mail.account.account2.server", "server2");
user_pref("mail.server.server2.type", "none");"#;
        let list = thunderbird_accounts(prefs);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["incoming"]["port"], 993);
        assert_eq!(list[0]["smtp"]["port"], 465);
        assert_eq!(list[0]["name"], "Anna \"A\"");
    }
}
