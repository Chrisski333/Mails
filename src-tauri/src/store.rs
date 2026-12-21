//! Settings, accounts and small bits of state, kept in one JSON file.
//!
//! The file (`mails.json` in the data folder) holds:
//!
//! * `settings`    - everything the user chose (theme, rules, tags ...)
//! * `accounts`    - mail accounts; passwords and tokens only sealed (secrets.rs)
//! * `filelinks`   - services for large attachments (filelink.rs)
//! * `spamOrigins` - where messages marked as spam came from ("Not spam")
//! * `ruleSeen`    - messages the rules already handled
//! * `mdnDone`     - read receipts already answered or declined
//!
//! Every value the interface sends is *cleaned* before it is stored (wrong
//! types, overlong strings, unknown options): a damaged or hand-edited file
//! can never make the program misbehave. Writes go to a temporary file that
//! then replaces the real one, so a crash never leaves half a file behind.

use crate::error::{ApiError, ApiResult};
use crate::json::{self, arr, is_true, not_false, num, obj, s};
use crate::secrets::Secrets;
use crate::shared;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Name of the data file inside the data folder.
pub const DATA_FILE: &str = "mails.json";

/// Messages per page in the message list (0 = all).
pub const DEFAULT_PAGE_SIZE: u64 = 50;
/// Page sizes the account settings offer ("all" = everything at once).
pub const PAGE_SIZES: [u64; 4] = [25, 50, 100, 200];

const THEMES: [&str; 3] = ["system", "light", "dark"];
const MDN_POLICIES: [&str; 3] = ["ask", "never", "always"];
const FONT_SIZES: [&str; 4] = ["small", "normal", "large", "larger"];
const READING_PANES: [&str; 3] = ["right", "bottom", "off"];
const UNDO_SEND_SECONDS: [f64; 5] = [0.0, 5.0, 10.0, 20.0, 30.0];
const RULE_FIELDS: [&str; 6] = ["from", "to", "subject", "any", "hasAttachments", "priority"];
const RULE_OPS: [&str; 5] = ["contains", "notContains", "is", "startsWith", "endsWith"];
const RULE_ACTIONS: [&str; 6] = ["move", "read", "flag", "tag", "delete", "junk"];
/// Kinds of services for large attachments.
pub const FILELINK_TYPES: [&str; 4] = ["nextcloud", "webdav", "onedrive", "gdrive"];
/// Folder the large attachments are uploaded to when none is given.
pub const FILELINK_FOLDER: &str = "Mails";
const SPAM_ORIGIN_DAYS: i64 = 180;
const SPAM_ORIGIN_MAX: usize = 2000;
const SEEN_MAX: usize = 5000;
/// Identifier of backup files (backup:export / backup:import).
pub const BACKUP_FORMAT: &str = "mails-backup";

/// The five tags every new installation starts with. Their IMAP keywords
/// ($label1 ...) are the ones other mail programs use for the same colours.
pub fn default_tags() -> Value {
    json!([
        { "id": "important", "name": "", "color": "#ff0000", "keyword": "$label1" },
        { "id": "work", "name": "", "color": "#ff9900", "keyword": "$label2" },
        { "id": "personal", "name": "", "color": "#009900", "keyword": "$label3" },
        { "id": "todo", "name": "", "color": "#3333ff", "keyword": "$label4" },
        { "id": "later", "name": "", "color": "#993399", "keyword": "$label5" }
    ])
}

/// Settings of a fresh installation.
pub fn default_settings() -> Value {
    json!({
        "language": "auto",          // 'auto' (follow the system) or a code from i18n.js
        "theme": "system",           // 'system' | 'light' | 'dark'
        "autoUpdate": true,          // look for new versions automatically
        "groups": [],
        "activeGroup": "all",        // group shown in the sidebar ('all' = all accounts)
        "loadRemoteImages": false,   // privacy: block tracking pixels by default
        "trackingProtection": true,
        "phishingHint": true,
        "autocrypt": true,           // send the own OpenPGP key in the Autocrypt header
        "wkdLookup": true,           // look for keys at the recipient's own domain
        "certOnlineCheck": true,     // S/MIME: fetch intermediates, ask OCSP / CRLs
        "keyserverLookup": false,    // ask keys.openpgp.org (it learns the address)
        "protectSubject": false,     // encrypted messages: "..." as the visible subject
        "offlineCache": true,
        "systemSearch": false,
        "offlineDownload": true,
        "collapsed": [],
        "sidebarOrder": [],
        "mailboxOrder": [],
        "folderOrder": {},
        "fontSize": "normal",
        "compactList": false,
        "listPhotos": true,
        "paneSizes": {},
        "readingPane": "right",
        "confirmTrash": true,
        "undoSend": 0,
        "confirmDelete": true,
        "newsletterNote": true,
        "hiddenLists": [],
        "remoteSenders": [],
        "listSort": { "field": "date", "dir": "desc", "groups": false },
        "filelinkThreshold": 10,
        "checkInterval": 5,          // minutes between automatic mail checks
        "smartMailboxes": true,
        "savedSearches": [],
        "templates": [],
        "rules": [],
        "blockedSenders": [],
        "tags": default_tags(),
        "composeFormat": "html",
        "spellLanguages": [],
        "mdnPolicy": "ask",
        "collectRecipients": true,
        "contactsSync": { "accountId": "" },
        "oauth": { "googleClientId": "", "googleClientSecret": "", "microsoftClientId": "" }
    })
}

/* ------------------------------------------------------------------ */
/* Cleaning                                                            */
/* ------------------------------------------------------------------ */

/// Keep only well-formed filter rules (conditions and actions known).
pub fn clean_rules(rules: &Value) -> Value {
    let mut out = Vec::new();
    for r in arr(rules).iter().filter(|r| r.is_object()) {
        let conditions: Vec<Value> = arr(&r["conditions"])
            .iter()
            .filter(|c| c["field"].as_str().is_some_and(|f| RULE_FIELDS.contains(&f)))
            .map(|c| {
                let op = c["op"].as_str().filter(|o| RULE_OPS.contains(o)).unwrap_or("contains");
                json!({ "field": c["field"], "op": op, "value": s(&c["value"], 500) })
            })
            .collect();
        let actions: Vec<Value> = arr(&r["actions"])
            .iter()
            .filter_map(|a| {
                let t = a["type"].as_str().filter(|t| RULE_ACTIONS.contains(t))?;
                Some(match t {
                    "move" => json!({ "type": "move", "folder": s(&a["folder"], 1000) }),
                    "tag" => json!({ "type": "tag", "tagId": s(&a["tagId"], 64) }),
                    _ => json!({ "type": t }),
                })
            })
            .collect();
        if conditions.is_empty() || actions.is_empty() {
            continue;
        }
        out.push(json!({
            "id": json::id_or_new(&r["id"]),
            "name": s(&r["name"], 200),
            "enabled": not_false(&r["enabled"]),
            "accountId": s(&r["accountId"], 64),
            "match": if r["match"] == "any" { "any" } else { "all" },
            "conditions": conditions,
            "actions": actions,
            "stop": json::truthy(&r["stop"])
        }));
    }
    Value::Array(out)
}

/// Tags: unique ids and IMAP keywords (only characters IMAP allows in a
/// keyword), colours as "#rrggbb", at most 100.
pub fn clean_tags(tags: &Value) -> Value {
    let Some(list) = tags.as_array() else { return default_tags() };
    let mut ids = HashSet::new();
    let mut keywords = HashSet::new();
    let mut out = Vec::new();
    for x in list {
        if !x.is_object() || !json::valid_id(&x["id"]) || ids.contains(x["id"].as_str().unwrap_or_default()) {
            continue;
        }
        let keyword: String = s(&x["keyword"], 64)
            .chars()
            .map(|c| if !('\x21'..='\x7e').contains(&c) || "(){}%*\"\\]".contains(c) { '_' } else { c })
            .collect();
        if keyword.is_empty() || keywords.contains(&keyword.to_lowercase()) {
            continue;
        }
        ids.insert(x["id"].as_str().unwrap_or_default().to_string());
        keywords.insert(keyword.to_lowercase());
        let color = x["color"].as_str().filter(|c| json::is_hex_color(c)).map(|c| c.to_lowercase());
        out.push(json!({
            "id": x["id"], "name": s(&x["name"], 100).trim(),
            "color": color.unwrap_or_else(|| "#808080".into()), "keyword": keyword
        }));
    }
    out.truncate(100);
    Value::Array(out)
}

/// Blocked senders: "user@domain" or "@domain", lower case, unique.
pub fn clean_blocked(list: &Value) -> Value {
    let mut seen = Vec::<String>::new();
    for x in arr(list).iter().filter_map(|x| x.as_str()) {
        let v = x.trim().to_lowercase();
        let ok = match v.split_once('@') {
            Some((user, domain)) => {
                !user.contains(char::is_whitespace)
                    && !domain.is_empty()
                    && !domain.contains(['@', ' '])
                    && domain.split_once('.').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
                    && !domain.contains(char::is_whitespace)
            }
            None => false,
        };
        if ok && !seen.contains(&v) {
            seen.push(v);
        }
    }
    json!(seen)
}

/// Unique lower-case keys (at most `max` long), the newest 5000.
fn clean_keys(list: &Value, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in arr(list).iter().filter_map(|x| x.as_str()) {
        let v = v.trim().to_lowercase();
        if !v.is_empty() && v.chars().count() <= max && !out.contains(&v) {
            out.push(v);
        }
    }
    let skip = out.len().saturating_sub(5000);
    out.split_off(skip)
}

/// Templates (whole messages) and text snippets (inserted by shortcut).
pub fn clean_templates(list: &Value) -> Value {
    let out: Vec<Value> = arr(list)
        .iter()
        .filter(|x| x["name"].as_str().is_some_and(|n| !n.trim().is_empty()))
        .take(500)
        .map(|x| {
            let snippet = x["kind"] == "snippet";
            json!({
                "id": json::id_or_new(&x["id"]),
                "kind": if snippet { "snippet" } else { "template" },
                "name": s(&x["name"], 200).trim(),
                "subject": if snippet { String::new() } else { s(&x["subject"], 1000) },
                "html": s(&x["html"], 2 * 1024 * 1024),
                "shortcut": if snippet { s(&x["shortcut"], 30).split_whitespace().collect::<String>() } else { String::new() }
            })
        })
        .collect();
    Value::Array(out)
}

/// Clean all settings in place (see the comments of default_settings).
pub fn clean_settings(settings: &mut Value) {
    if !settings.is_object() {
        *settings = default_settings();
    }
    let st = settings.as_object_mut().expect("object");
    let get = |st: &Map<String, Value>, k: &str| st.get(k).cloned().unwrap_or(Value::Null);
    let pick = |v: Value, allowed: &[&str], fallback: &str| -> Value {
        match v.as_str() {
            Some(x) if allowed.contains(&x) => v,
            _ => json!(fallback),
        }
    };

    st.insert("theme".into(), pick(get(st, "theme"), &THEMES, "system"));
    let groups: Vec<Value> = arr(&get(st, "groups"))
        .into_iter()
        .filter(|g| g["id"].is_string() && g["name"].is_string())
        .collect();
    st.insert("groups".into(), json!(groups));
    if !get(st, "collapsed").is_array() {
        st.insert("collapsed".into(), json!([]));
    }
    let sort = get(st, "listSort");
    let field = sort["field"].as_str().filter(|f| ["date", "from", "subject", "size"].contains(f)).unwrap_or("date");
    st.insert(
        "listSort".into(),
        json!({ "field": field, "dir": if sort["dir"] == "asc" { "asc" } else { "desc" }, "groups": is_true(&sort["groups"]) }),
    );
    for k in ["sidebarOrder", "mailboxOrder"] {
        let list: Vec<Value> = arr(&get(st, k))
            .into_iter()
            .filter(|x| x.as_str().is_some_and(|t| t.chars().count() <= 200))
            .take(500)
            .collect();
        st.insert(k.into(), json!(list));
    }
    let folder_order: Map<String, Value> = obj(&get(st, "folderOrder"))
        .into_iter()
        .filter(|(id, list)| json::valid_id_str(id) && list.is_array())
        .take(100)
        .map(|(id, list)| {
            let l: Vec<Value> =
                arr(&list).into_iter().filter(|x| x.as_str().is_some_and(|t| t.chars().count() <= 1000)).take(2000).collect();
            (id, json!(l))
        })
        .collect();
    st.insert("folderOrder".into(), Value::Object(folder_order));
    st.insert("fontSize".into(), pick(get(st, "fontSize"), &FONT_SIZES, "normal"));
    for k in ["compactList", "keyserverLookup", "protectSubject"] {
        st.insert(k.into(), json!(is_true(&get(st, k))));
    }
    for k in [
        "quickFilterBar", "listPhotos", "phishingHint", "autocrypt", "wkdLookup", "certOnlineCheck", "confirmTrash",
        "confirmDelete", "newsletterNote", "smartMailboxes", "collectRecipients",
    ] {
        st.insert(k.into(), json!(not_false(&get(st, k))));
    }
    let panes = get(st, "paneSizes");
    let mut sizes = Map::new();
    for (k, min, max) in [("side", 150.0, 600.0), ("list", 220.0, 1400.0), ("listHeight", 100.0, 1600.0)] {
        if let Some(n) = num(&panes[k]).filter(|n| n.is_finite()).map(f64::round) {
            if n >= min && n <= max && !panes[k].is_null() {
                sizes.insert(k.into(), json!(n as i64));
            }
        }
    }
    st.insert("paneSizes".into(), Value::Object(sizes));
    st.insert("readingPane".into(), pick(get(st, "readingPane"), &READING_PANES, "right"));
    let undo = num(&get(st, "undoSend")).filter(|n| UNDO_SEND_SECONDS.contains(n)).unwrap_or(0.0);
    st.insert("undoSend".into(), json!(undo as i64));
    st.insert("hiddenLists".into(), json!(clean_keys(&get(st, "hiddenLists"), 300)));
    let remote: Vec<String> = clean_keys(&get(st, "remoteSenders"), 320)
        .into_iter()
        .filter(|a| a.split_once('@').is_some_and(|(u, d)| !u.is_empty() && !d.is_empty() && !d.contains('@')))
        .collect();
    st.insert("remoteSenders".into(), json!(remote));
    let interval = num(&get(st, "checkInterval")).filter(|n| n.is_finite() && *n >= 1.0).unwrap_or(5.0);
    st.insert("checkInterval".into(), json!(interval));
    if !get(st, "language").is_string() {
        st.insert("language".into(), json!("auto"));
    }
    let oauth = get(st, "oauth");
    let defaults = default_settings();
    st.insert(
        "oauth".into(),
        if oauth.is_object() { json::merge(&defaults["oauth"], &oauth) } else { defaults["oauth"].clone() },
    );
    let searches: Vec<Value> = arr(&get(st, "savedSearches"))
        .into_iter()
        .filter(|x| x["query"].as_str().is_some_and(|q| !q.trim().is_empty()))
        .map(|x| {
            let q = s(&x["query"], 500);
            let name = s(&x["name"], 200);
            json!({ "id": json::id_or_new(&x["id"]), "name": if name.is_empty() { json::truncate(&q, 200) } else { name }, "query": q })
        })
        .collect();
    st.insert("savedSearches".into(), json!(searches));
    st.insert("templates".into(), clean_templates(&get(st, "templates")));
    st.insert("rules".into(), clean_rules(&get(st, "rules")));
    st.insert("blockedSenders".into(), clean_blocked(&get(st, "blockedSenders")));
    st.insert("tags".into(), clean_tags(&get(st, "tags")));
    st.insert("mdnPolicy".into(), pick(get(st, "mdnPolicy"), &MDN_POLICIES, "ask"));
    if get(st, "composeFormat") != "text" {
        st.insert("composeFormat".into(), json!("html"));
    }
    let threshold = num(&get(st, "filelinkThreshold"))
        .filter(|n| n.is_finite())
        .map(|n| n.round().clamp(1.0, 1000.0))
        .unwrap_or(10.0);
    st.insert("filelinkThreshold".into(), json!(threshold as i64));
    let langs: Vec<Value> = arr(&get(st, "spellLanguages"))
        .into_iter()
        .filter(|l| l.as_str().is_some_and(valid_language_tag))
        .take(5)
        .collect();
    st.insert("spellLanguages".into(), json!(langs));
    st.insert("readerToolbar".into(), shared::toolbar_clean(&get(st, "readerToolbar")));
    st.insert("sendWarnings".into(), shared::send_warnings(&get(st, "sendWarnings")));
    if !get(st, "contactsSync").is_object() {
        st.insert("contactsSync".into(), json!({ "accountId": "" }));
    }
}

/// "de", "en-US", "sr-Latn" ...: `^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$`
fn valid_language_tag(l: &str) -> bool {
    let mut parts = l.split('-');
    let first = parts.next().unwrap_or_default();
    (2..=3).contains(&first.len())
        && first.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|p| (2..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Clean the user-editable parts of an account record (only keys present).
pub fn clean_account(record: &mut Map<String, Value>) {
    if let Some(c) = record.get("color") {
        if !c.as_str().is_some_and(json::is_hex_color) {
            record.insert("color".into(), json!(""));
        }
    }
    if let Some(sig) = record.get("signature") {
        let v = s(sig, 20000);
        record.insert("signature".into(), json!(v));
    }
    if let Some(sieve) = record.get("sieve").cloned() {
        let host = s(&sieve["host"], 255).trim().to_string();
        let port = num(&sieve["port"]).filter(|p| p.fract() == 0.0 && *p > 0.0 && *p < 65536.0).unwrap_or(4190.0);
        record.insert("sieve".into(), if host.is_empty() { Value::Null } else { json!({ "host": host, "port": port as u16 }) });
    }
    if let Some(ids) = record.get("identities").cloned() {
        let list: Vec<Value> = arr(&ids)
            .iter()
            .filter(|i| i["email"].as_str().is_some_and(|e| plain_address(e.trim())))
            .map(|i| {
                json!({
                    "id": json::id_or_new(&i["id"]), "name": s(&i["name"], 200),
                    "email": i["email"].as_str().unwrap_or_default().trim(), "signature": s(&i["signature"], 20000)
                })
            })
            .collect();
        record.insert("identities".into(), json!(list));
    }
    if let Some(c) = record.get("cleanup").cloned() {
        let days = |v: &Value| num(v).filter(|n| n.is_finite()).map(f64::round).filter(|n| *n > 0.0).map_or(0, |n| n.min(3650.0) as i64);
        record.insert("cleanup".into(), json!({ "trash": days(&c["trash"]), "junk": days(&c["junk"]) }));
    }
    if let Some(list) = record.get("offlineFolders").cloned() {
        let mut out: Vec<String> = Vec::new();
        for p in arr(&list).iter().filter_map(|p| p.as_str()) {
            if !p.is_empty() && p.chars().count() <= 1000 && !out.iter().any(|x| x == p) {
                out.push(p.to_string());
            }
        }
        out.truncate(200);
        record.insert("offlineFolders".into(), json!(out));
    }
    if let Some(size) = record.get("pageSize").cloned() {
        let v = if size == "all" {
            json!("all")
        } else {
            match num(&size) {
                Some(n) if PAGE_SIZES.iter().any(|p| *p as f64 == n) => json!(n as u64),
                _ => json!(DEFAULT_PAGE_SIZE),
            }
        };
        record.insert("pageSize".into(), v);
    }
}

/// "user@domain" without spaces or angle brackets.
pub fn plain_address(e: &str) -> bool {
    match e.split_once('@') {
        Some((u, d)) => {
            !u.is_empty() && !d.is_empty() && !d.contains('@') && !e.contains(|c: char| c.is_whitespace() || c == '<' || c == '>')
        }
        None => false,
    }
}

/// Page size of an account: Some(n), or None for "all messages".
pub fn page_size(account: &Value) -> Option<u64> {
    match &account["pageSize"] {
        Value::String(v) if v == "all" => None,
        v => Some(num(v).filter(|n| n.fract() == 0.0 && *n > 0.0).map_or(DEFAULT_PAGE_SIZE, |n| n as u64)),
    }
}

/// First and end index of `page` (end None = to the end).
pub fn page_range(page: u64, size: Option<u64>) -> (u64, Option<u64>) {
    match size {
        None => {
            if page > 0 { (0, Some(0)) } else { (0, None) }
        }
        Some(n) => (page * n, Some((page + 1) * n)),
    }
}

/* ------------------------------------------------------------------ */
/* The store                                                           */
/* ------------------------------------------------------------------ */

/// Settings, accounts and state of one data folder.
pub struct Store {
    file: PathBuf,
    data: Mutex<Option<Value>>,
    secrets: Arc<Secrets>,
}

impl Store {
    pub fn new(dir: &Path, secrets: Arc<Secrets>) -> Self {
        Self { file: dir.join(DATA_FILE), data: Mutex::new(None), secrets }
    }

    pub fn secrets(&self) -> &Arc<Secrets> {
        &self.secrets
    }

    /// Read the file once; later calls use the copy in memory.
    fn with<R>(&self, f: impl FnOnce(&mut Value) -> R) -> R {
        let mut guard = self.data.lock();
        if guard.is_none() {
            *guard = Some(self.read_file());
        }
        f(guard.as_mut().expect("loaded"))
    }

    /// Change the data and write it to disk.
    fn change<R>(&self, f: impl FnOnce(&mut Value) -> ApiResult<R>) -> ApiResult<R> {
        let mut guard = self.data.lock();
        if guard.is_none() {
            *guard = Some(self.read_file());
        }
        let data = guard.as_mut().expect("loaded");
        let out = f(data)?;
        write_atomic(&self.file, &serde_json::to_vec_pretty(data)?)?;
        Ok(out)
    }

    fn read_file(&self) -> Value {
        let raw: Value = std::fs::read(&self.file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let mut settings = json::merge(&default_settings(), &raw["settings"]);
        settings["oauth"] = json::merge(&default_settings()["oauth"], &raw["settings"]["oauth"]);
        clean_settings(&mut settings);
        let o = |k: &str| if raw[k].is_object() { raw[k].clone() } else { json!({}) };
        json!({
            "accounts": if raw["accounts"].is_array() { raw["accounts"].clone() } else { json!([]) },
            "spamOrigins": o("spamOrigins"),
            "ruleSeen": o("ruleSeen"),
            "mdnDone": o("mdnDone"),
            "filelinks": if raw["filelinks"].is_array() { raw["filelinks"].clone() } else { json!([]) },
            "settings": settings
        })
    }

    /// Forget the copy in memory (after the file was replaced, e.g. by the
    /// portable mode's re-encryption).
    pub fn reload(&self) {
        *self.data.lock() = None;
    }

    /* ---- settings ---- */

    pub fn settings(&self) -> Value {
        self.with(|d| d["settings"].clone())
    }

    /// Merge the given settings into the stored ones and clean them.
    pub fn save_settings(&self, update: &Value) -> ApiResult {
        self.change(|d| {
            let mut next = json::merge(&d["settings"], update);
            clean_settings(&mut next);
            d["settings"] = next.clone();
            Ok(next)
        })
    }

    /* ---- accounts ---- */

    /// All accounts for the interface: without secrets, with `hasSecret`.
    pub fn list_accounts(&self) -> Value {
        self.with(|d| {
            let list: Vec<Value> = arr(&d["accounts"])
                .into_iter()
                .map(|mut a| {
                    let has = a["secret"].as_str().is_some_and(|x| !x.is_empty());
                    if let Some(o) = a.as_object_mut() {
                        o.remove("secret");
                        o.remove("contactsToken");
                        o.insert("hasSecret".into(), json!(has));
                    }
                    a
                })
                .collect();
            json!(list)
        })
    }

    /// Ids of all accounts in their order.
    pub fn account_ids(&self) -> Vec<String> {
        self.with(|d| arr(&d["accounts"]).iter().filter_map(|a| a["id"].as_str().map(String::from)).collect())
    }

    /// One account with its secret in clear text (for the mail backends).
    pub fn account(&self, id: &str) -> ApiResult {
        self.with(|d| {
            let acc = arr(&d["accounts"]).into_iter().find(|a| a["id"] == id);
            match acc {
                Some(mut a) => {
                    let plain = self.secrets.decrypt(a["secret"].as_str().unwrap_or_default());
                    a["secret"] = json!(plain);
                    Ok(a)
                }
                None => Err(ApiError::new("Unknown account", "NOT_FOUND")),
            }
        })
    }

    /// Create or update an account; `secret` (when present) is sealed.
    pub fn save_account(&self, account: &Value) -> ApiResult<String> {
        if !account.is_object() {
            return Err(ApiError::msg("Invalid account"));
        }
        if !account["id"].is_null() && !json::valid_id(&account["id"]) {
            return Err(ApiError::msg("Invalid account id"));
        }
        let id = account["id"].as_str().map(String::from).unwrap_or_else(json::new_id);
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            let pos = list.iter().position(|a| a["id"] == id.as_str());
            let mut record = pos.map(|i| obj(&list[i])).unwrap_or_default();
            let old_secret = record.get("secret").cloned();
            for (k, v) in obj(account) {
                record.insert(k, v);
            }
            record.insert("id".into(), json!(id));
            match account.get("secret") {
                Some(v) if !v.is_null() => {
                    record.insert("secret".into(), json!(self.secrets.encrypt(v.as_str().unwrap_or_default())));
                }
                _ => {
                    record.insert("secret".into(), old_secret.unwrap_or(json!("")));
                }
            }
            record.remove("hasSecret");
            clean_account(&mut record);
            match pos {
                Some(i) => list[i] = Value::Object(record),
                None => list.push(Value::Object(record)),
            }
            Ok(id.clone())
        })
    }

    /// Change single fields of an account without touching its secret.
    pub fn patch_account(&self, id: &str, patch: &Value) -> ApiResult<()> {
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            let acc = list.iter_mut().find(|a| a["id"] == id).ok_or_else(|| ApiError::new("Unknown account", "NOT_FOUND"))?;
            let mut record = obj(acc);
            for (k, v) in obj(patch) {
                if k != "id" && k != "secret" {
                    record.insert(k, v);
                }
            }
            clean_account(&mut record);
            *acc = Value::Object(record);
            Ok(())
        })
    }

    /// Store a new secret (refreshed OAuth token) for an account.
    pub fn set_account_secret(&self, id: &str, secret: &str) -> ApiResult<()> {
        let sealed = self.secrets.encrypt(secret);
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            if let Some(acc) = list.iter_mut().find(|a| a["id"] == id) {
                acc["secret"] = json!(sealed);
            }
            Ok(())
        })
    }

    /// Remove an account and everything the settings kept about it.
    pub fn delete_account(&self, id: &str) -> ApiResult<()> {
        self.change(|d| {
            if let Some(list) = d["accounts"].as_array_mut() {
                list.retain(|a| a["id"] != id);
            }
            for k in ["spamOrigins", "ruleSeen", "mdnDone"] {
                if let Some(m) = d[k].as_object_mut() {
                    m.remove(id);
                }
            }
            let st = &mut d["settings"];
            let a_key = format!("a:{id}");
            let f_key = format!("f:{id}:");
            let collapsed: Vec<Value> = arr(&st["collapsed"])
                .into_iter()
                .filter(|k| k.as_str().is_some_and(|k| !k.starts_with(&a_key) && !k.starts_with(&f_key)))
                .collect();
            st["collapsed"] = json!(collapsed);
            let order: Vec<Value> = arr(&st["sidebarOrder"]).into_iter().filter(|k| *k != a_key.as_str()).collect();
            st["sidebarOrder"] = json!(order);
            if let Some(m) = st["folderOrder"].as_object_mut() {
                m.remove(id);
            }
            Ok(())
        })
    }

    /// Put accounts into groups ({accountId: groupId|null}).
    pub fn set_account_groups(&self, mapping: &Value) -> ApiResult<()> {
        let map = obj(mapping);
        self.change(|d| {
            for acc in d["accounts"].as_array_mut().expect("array") {
                let id = acc["id"].as_str().unwrap_or_default().to_string();
                if let Some(g) = map.get(&id) {
                    acc["groupId"] = if g.as_str().is_some_and(|x| !x.is_empty()) { g.clone() } else { Value::Null };
                }
            }
            Ok(())
        })
    }

    /// New order of the accounts (ids not given go to the end).
    pub fn reorder_accounts(&self, ids: &Value) -> ApiResult<()> {
        let ids: Vec<String> = arr(ids).iter().filter_map(|x| x.as_str().map(String::from)).collect();
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            list.sort_by_key(|a| ids.iter().position(|x| a["id"] == x.as_str()).unwrap_or(usize::MAX));
            Ok(())
        })
    }

    /// Folder kept for offline use on/off; returns the new list.
    pub fn set_offline_folder(&self, account: &str, folder: &str, on: bool) -> ApiResult {
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            let acc = list.iter_mut().find(|a| a["id"] == account).ok_or_else(|| ApiError::new("Unknown account", "NOT_FOUND"))?;
            let mut folders: Vec<String> = arr(&acc["offlineFolders"]).iter().filter_map(|x| x.as_str().map(String::from)).collect();
            folders.retain(|f| f != folder);
            if on {
                folders.push(folder.to_string());
            }
            let mut rec = obj(acc);
            rec.insert("offlineFolders".into(), json!(folders));
            clean_account(&mut rec);
            *acc = Value::Object(rec);
            Ok(acc["offlineFolders"].clone())
        })
    }

    /* ---- linked address books ---- */

    /// The address book linked to an account, with its token in clear text.
    pub fn contacts_link(&self, id: &str) -> Option<Value> {
        self.with(|d| {
            let acc = arr(&d["accounts"]).into_iter().find(|a| a["id"] == id)?;
            if !acc["contactsLink"].is_object() {
                return None;
            }
            let mut link = acc["contactsLink"].clone();
            link["token"] = json!(self.secrets.decrypt(acc["contactsToken"].as_str().unwrap_or_default()));
            Some(link)
        })
    }

    /// Link (Some) or unlink (None) an address book.
    pub fn set_contacts_link(&self, id: &str, link: Option<&Value>) -> ApiResult<()> {
        let sealed = link.and_then(|l| l.get("token")).filter(|t| !t.is_null()).map(|t| self.secrets.encrypt(t.as_str().unwrap_or_default()));
        self.change(|d| {
            let list = d["accounts"].as_array_mut().expect("array");
            let acc = list.iter_mut().find(|a| a["id"] == id).ok_or_else(|| ApiError::new("Unknown account", "NOT_FOUND"))?;
            let o = acc.as_object_mut().expect("object");
            match link {
                None => {
                    o.remove("contactsLink");
                    o.remove("contactsToken");
                }
                Some(l) => {
                    let mut next = obj(o.get("contactsLink").unwrap_or(&Value::Null));
                    for (k, v) in obj(l) {
                        if k != "token" {
                            next.insert(k, v);
                        }
                    }
                    let next = Value::Object(next);
                    let kind = next["kind"].as_str().filter(|k| ["google", "microsoft", "carddav"].contains(k)).unwrap_or("carddav");
                    let book = next["book"].as_str().filter(|b| b.to_ascii_lowercase().starts_with("https://")).map(|b| json::truncate(b, 2000));
                    let stats = if next["stats"].is_object() {
                        let mut m = Map::new();
                        for k in ["pulled", "pushed", "deleted", "conflicts"] {
                            m.insert(k.into(), json!(num(&next["stats"][k]).filter(|n| n.is_finite()).unwrap_or(0.0).max(0.0)));
                        }
                        Value::Object(m)
                    } else {
                        Value::Null
                    };
                    o.insert(
                        "contactsLink".into(),
                        json!({ "kind": kind, "book": book.unwrap_or_default(), "lastSync": s(&next["lastSync"], 40),
                                "lastError": s(&next["lastError"], 500), "stats": stats }),
                    );
                    if let Some(t) = sealed {
                        o.insert("contactsToken".into(), json!(t));
                    }
                }
            }
            Ok(())
        })
    }

    /* ---- services for large attachments ---- */

    pub fn list_filelinks(&self) -> Value {
        self.with(|d| {
            let list: Vec<Value> = arr(&d["filelinks"])
                .into_iter()
                .map(|mut f| {
                    let has = f["secret"].as_str().is_some_and(|x| !x.is_empty());
                    if let Some(o) = f.as_object_mut() {
                        o.remove("secret");
                        o.insert("hasSecret".into(), json!(has));
                    }
                    f
                })
                .collect();
            json!(list)
        })
    }

    pub fn filelink(&self, id: &str) -> ApiResult {
        self.with(|d| {
            let mut f = arr(&d["filelinks"])
                .into_iter()
                .find(|f| f["id"] == id)
                .ok_or_else(|| ApiError::new("Unknown service for large attachments.", "FILELINK_UNKNOWN"))?;
            f["secret"] = json!(self.secrets.decrypt(f["secret"].as_str().unwrap_or_default()));
            Ok(f)
        })
    }

    pub fn save_filelink(&self, f: &Value) -> ApiResult<String> {
        if !f["id"].is_null() && !json::valid_id(&f["id"]) {
            return Err(ApiError::msg("Invalid id"));
        }
        let kind = f["type"].as_str().filter(|t| FILELINK_TYPES.contains(t)).ok_or_else(|| ApiError::msg("Unknown kind of service"))?;
        let id = f["id"].as_str().map(String::from).unwrap_or_else(json::new_id);
        let https = |u: &Value| -> String {
            let v = s(u, 1000).trim().trim_end_matches('/').to_string();
            let l = v.to_ascii_lowercase();
            let local = ["http://localhost", "http://127.0.0.1"].iter().any(|p| {
                l.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || rest.starts_with(':'))
            });
            if l.starts_with("https://") || local { v } else { String::new() }
        };
        let name = s(&f["name"], 100).trim().to_string();
        let folder = s(&f["folder"], 200).trim().trim_matches('/').to_string();
        let sealed = f.get("secret").filter(|x| !x.is_null()).map(|x| self.secrets.encrypt(x.as_str().unwrap_or_default()));
        self.change(|d| {
            let list = d["filelinks"].as_array_mut().expect("array");
            let pos = list.iter().position(|x| x["id"] == id.as_str());
            let old_secret = pos.map(|i| list[i]["secret"].clone()).unwrap_or(json!(""));
            let record = json!({
                "id": id, "type": kind,
                "name": if name.is_empty() { kind.to_string() } else { name },
                "url": https(&f["url"]), "publicUrl": https(&f["publicUrl"]),
                "user": s(&f["user"], 200).trim(),
                "folder": if folder.is_empty() { FILELINK_FOLDER.to_string() } else { folder },
                "email": s(&f["email"], 200).trim(),
                "secret": sealed.map(Value::from).unwrap_or(old_secret)
            });
            match pos {
                Some(i) => list[i] = record,
                None => list.push(record),
            }
            Ok(id.clone())
        })
    }

    pub fn delete_filelink(&self, id: &str) -> ApiResult<()> {
        self.change(|d| {
            if let Some(list) = d["filelinks"].as_array_mut() {
                list.retain(|x| x["id"] != id);
            }
            Ok(())
        })
    }

    /* ---- spam origins, rules, receipts ---- */

    /// Remember the folder a message marked as spam came from.
    pub fn remember_spam_origin(&self, account: &str, message_id: &str, folder: &str) -> ApiResult<()> {
        if message_id.is_empty() {
            return Ok(());
        }
        self.change(|d| {
            let now = json::now_ms();
            let mut map = obj(&d["spamOrigins"][account]);
            map.insert(message_id.into(), json!({ "folder": folder, "at": now }));
            let limit = now - SPAM_ORIGIN_DAYS * 86_400_000;
            let mut entries: Vec<(String, Value)> = map.into_iter().filter(|(_, v)| v["at"].as_i64().unwrap_or(0) >= limit).collect();
            entries.sort_by_key(|(_, v)| std::cmp::Reverse(v["at"].as_i64().unwrap_or(0)));
            entries.truncate(SPAM_ORIGIN_MAX);
            d["spamOrigins"][account] = Value::Object(entries.into_iter().collect());
            Ok(())
        })
    }

    /// The folder a message came from before it was marked as spam (once).
    pub fn take_spam_origin(&self, account: &str, message_id: &str) -> Option<String> {
        if message_id.is_empty() {
            return None;
        }
        self.change(|d| {
            let folder = d["spamOrigins"][account][message_id]["folder"].as_str().map(String::from);
            if folder.is_some() {
                if let Some(m) = d["spamOrigins"][account].as_object_mut() {
                    m.remove(message_id);
                }
            }
            Ok(folder)
        })
        .ok()
        .flatten()
    }

    /// Message keys the rules already handled (None = never ran).
    pub fn rule_seen(&self, account: &str) -> Option<HashSet<String>> {
        self.with(|d| d["ruleSeen"][account].as_array().map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect()))
    }

    pub fn add_rule_seen(&self, account: &str, keys: &[String]) -> ApiResult<()> {
        self.change(|d| {
            let mut list: Vec<String> = arr(&d["ruleSeen"][account]).iter().filter_map(|x| x.as_str().map(String::from)).collect();
            for k in keys {
                if !list.contains(k) {
                    list.push(k.clone());
                }
            }
            let skip = list.len().saturating_sub(SEEN_MAX);
            d["ruleSeen"][account] = json!(list[skip..]);
            Ok(())
        })
    }

    pub fn mdn_handled(&self, account: &str, message_id: &str) -> bool {
        !message_id.is_empty() && self.with(|d| arr(&d["mdnDone"][account]).iter().any(|x| x == message_id))
    }

    pub fn set_mdn_handled(&self, account: &str, message_id: &str) -> ApiResult<()> {
        if message_id.is_empty() {
            return Ok(());
        }
        self.change(|d| {
            let mut list: Vec<Value> = arr(&d["mdnDone"][account]).into_iter().filter(|x| x != message_id).collect();
            list.push(json!(message_id));
            let skip = list.len().saturating_sub(SEEN_MAX);
            d["mdnDone"][account] = json!(list[skip..]);
            Ok(())
        })
    }

    /* ---- backup ---- */

    /// Settings and accounts for a backup file - without any secret.
    pub fn export_backup(&self, version: &str) -> Value {
        self.with(|d| {
            let mut settings = d["settings"].clone();
            settings["oauth"]["googleClientSecret"] = json!("");
            let accounts: Vec<Value> = arr(&d["accounts"])
                .into_iter()
                .map(|mut a| {
                    if let Some(o) = a.as_object_mut() {
                        for k in ["secret", "hasSecret", "contactsToken", "contactsLink"] {
                            o.remove(k);
                        }
                    }
                    a
                })
                .collect();
            json!({
                "format": BACKUP_FORMAT, "version": 1, "app": version,
                "created": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "settings": settings, "accounts": accounts
            })
        })
    }

    /// Restore a backup: settings are merged, accounts that are not there
    /// yet are added (without password: the user signs in again).
    pub fn import_backup(&self, backup: &Value) -> ApiResult {
        if backup["format"] != BACKUP_FORMAT || !backup["accounts"].is_array() || !backup["settings"].is_object() {
            return Err(ApiError::new("This file is not a backup of AUTEVICO Bureau Mails.", "NO_BACKUP"));
        }
        self.change(|d| {
            let keep = d["settings"]["oauth"]["googleClientSecret"].clone();
            let mut settings = json::merge(&json::merge(&default_settings(), &d["settings"]), &backup["settings"]);
            settings["oauth"] = json::merge(
                &json::merge(&default_settings()["oauth"], &d["settings"]["oauth"]),
                &backup["settings"]["oauth"],
            );
            if !backup["settings"]["oauth"]["googleClientSecret"].as_str().is_some_and(|x| !x.is_empty()) {
                settings["oauth"]["googleClientSecret"] = if keep.is_string() { keep } else { json!("") };
            }
            clean_settings(&mut settings);
            d["settings"] = settings;
            let key = |a: &Value| {
                format!("{}|{}|{}", s(&a["email"], 500), s(&a["incoming"]["host"], 500), s(&a["api"], 50)).to_lowercase()
            };
            let list = d["accounts"].as_array_mut().expect("array");
            let mut ids: HashSet<String> = list.iter().filter_map(|a| a["id"].as_str().map(String::from)).collect();
            let mut known: HashSet<String> = list.iter().map(key).collect();
            let (mut added, mut skipped) = (0, 0);
            for raw in arr(&backup["accounts"]) {
                if !raw.is_object() || !raw["email"].as_str().is_some_and(|e| !e.is_empty()) {
                    skipped += 1;
                    continue;
                }
                let id = raw["id"].as_str().unwrap_or_default().to_string();
                if !json::valid_id(&raw["id"]) || ids.contains(&id) || known.contains(&key(&raw)) {
                    skipped += 1;
                    continue;
                }
                let mut rec = obj(&raw);
                rec.remove("hasSecret");
                rec.insert("secret".into(), json!(""));
                rec.insert("restored".into(), json!(true));
                clean_account(&mut rec);
                known.insert(key(&raw));
                ids.insert(id);
                list.push(Value::Object(rec));
                added += 1;
            }
            let groups: HashSet<String> =
                arr(&d["settings"]["groups"]).iter().filter_map(|g| g["id"].as_str().map(String::from)).collect();
            for a in d["accounts"].as_array_mut().expect("array") {
                if a["groupId"].as_str().is_some_and(|g| !groups.contains(g)) {
                    a["groupId"] = Value::Null;
                }
            }
            Ok(json!({ "accounts": added, "skipped": skipped }))
        })
    }
}

/// Write `bytes` to `file` through a temporary file (owner-only access).
pub fn write_atomic(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension("tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("mails-store-{}", json::new_id()));
        let secrets = Arc::new(Secrets::new());
        secrets.init_portable();
        secrets.set_portable_key(Some([3u8; 32]));
        (Store::new(&dir, secrets), dir)
    }

    #[test]
    fn defaults_and_cleaning() {
        let (st, dir) = store();
        let s = st.settings();
        assert_eq!(s["theme"], "system");
        assert_eq!(s["tags"].as_array().unwrap().len(), 5);
        assert_eq!(s["readerToolbar"]["bar"][0], "reply");
        let saved = st
            .save_settings(&json!({ "theme": "neon", "undoSend": 7, "paneSizes": { "side": 900, "list": 300 },
                "filelinkThreshold": 5000, "spellLanguages": ["de", "en-US", "x y"], "blockedSenders": ["A@B.de", "@spam.org", "bad"] }))
            .unwrap();
        assert_eq!(saved["theme"], "system");
        assert_eq!(saved["undoSend"], 0);
        assert_eq!(saved["paneSizes"], json!({ "list": 300 }));
        assert_eq!(saved["filelinkThreshold"], 1000);
        assert_eq!(saved["spellLanguages"], json!(["de", "en-US"]));
        assert_eq!(saved["blockedSenders"], json!(["a@b.de", "@spam.org"]));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn accounts_and_secrets() {
        let (st, dir) = store();
        let id = st.save_account(&json!({ "email": "a@example.org", "secret": "pw", "pageSize": 33, "color": "red" })).unwrap();
        let list = st.list_accounts();
        assert_eq!(list[0]["hasSecret"], true);
        assert!(list[0].get("secret").is_none());
        assert_eq!(list[0]["pageSize"], 50);
        assert_eq!(list[0]["color"], "");
        assert_eq!(st.account(&id).unwrap()["secret"], "pw");
        // Saving without secret keeps it.
        st.save_account(&json!({ "id": id, "name": "A" })).unwrap();
        assert_eq!(st.account(&id).unwrap()["secret"], "pw");
        // The file on disk holds no clear text.
        let raw = std::fs::read_to_string(dir.join(DATA_FILE)).unwrap();
        assert!(raw.contains("pw1:") && !raw.contains("\"pw\""));
        let backup = st.export_backup("3.4.0");
        assert!(backup["accounts"][0].get("secret").is_none());
        st.delete_account(&id).unwrap();
        let r = st.import_backup(&backup).unwrap();
        assert_eq!(r["accounts"], 1);
        assert_eq!(st.list_accounts()[0]["hasSecret"], false);
        assert!(st.import_backup(&json!({ "format": "x" })).is_err());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn rules_and_tags() {
        let r = clean_rules(&json!([{ "conditions": [{ "field": "from", "op": "x", "value": "a" }], "actions": [{ "type": "move", "folder": "X" }] },
                                    { "conditions": [], "actions": [{ "type": "read" }] }]));
        assert_eq!(r.as_array().unwrap().len(), 1);
        assert_eq!(r[0]["conditions"][0]["op"], "contains");
        let t = clean_tags(&json!([{ "id": "a", "keyword": "foo bar", "color": "#ABCDEF" }, { "id": "b", "keyword": "FOO_BAR" }]));
        assert_eq!(t.as_array().unwrap().len(), 1);
        assert_eq!(t[0]["keyword"], "foo_bar");
        assert_eq!(t[0]["color"], "#abcdef");
        assert_eq!(page_range(2, Some(50)), (100, Some(150)));
        assert_eq!(page_range(1, None), (0, Some(0)));
    }
}
