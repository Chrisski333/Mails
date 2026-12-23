//! Key store for encryption and signatures (OpenPGP and S/MIME).
//!
//! Kept in "keys.json" in the per-user data folder, next to the settings -
//! never in the program folder or the repository.
//!
//! * `own`: the user's own keys, one or more per account:
//!   `{ id, type: "pgp"|"smime", accountId, emails[], fingerprint, label,
//!   algorithm, created, expires, publicKey, chain[], secret }`.
//!   `publicKey` is the armored OpenPGP public key or the PEM certificate;
//!   `chain` holds the PEM certificates of the issuers (S/MIME). `secret` is
//!   the secret key (armored OpenPGP key without passphrase / PKCS #8 PEM),
//!   sealed with the master key exactly like the account passwords.
//! * `peers`: the keys of other people, by lower-case e-mail address:
//!   `{ pgp: { publicKey, fingerprint, source, seen, firstSeen,
//!   preferEncrypt, verified, label, expires }, smime: { ... issuer } }`.
//!   source: autocrypt | wkd | keyserver | import | message;
//!   verified: the user compared the fingerprint (e.g. on the phone).
//! * `accounts`: per account `{ sign, encrypt, method }`: sign every message
//!   by default; encrypt "auto" (as soon as keys of all recipients are
//!   known), "always" or "never"; preferred method "pgp" or "smime".
//! * `authorities`: certificate authorities the user trusts for S/MIME in
//!   addition to those of the operating system.
//!
//! Nothing here is ever sent anywhere; the file is written with mode 0600.

use crate::error::ApiResult;
use crate::mail::mime::now_iso;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

const SOURCES: [&str; 5] = ["autocrypt", "wkd", "keyserver", "import", "message"];

static DATA: Mutex<Option<Value>> = Mutex::new(None);

fn file(app: &AppHandle) -> PathBuf {
    app.state::<crate::state::App>().data_dir.join("keys.json")
}

/// Forget the loaded data (after a backup was restored, in tests).
pub fn reset(_app: &AppHandle) {
    *DATA.lock() = None;
}

/// Work on the key data; `save`: write it afterwards.
fn with<T>(app: &AppHandle, save: bool, f: impl FnOnce(&mut Value) -> T) -> ApiResult<T> {
    let mut guard = DATA.lock();
    if guard.is_none() {
        let path = file(app);
        let mut d = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
                // Never throw away keys: the damaged file stays for a manual rescue.
                let _ = std::fs::copy(&path, path.with_extension("json.bad"));
                json!({})
            }),
            Err(_) => json!({}),
        };
        if !d.is_object() {
            d = json!({});
        }
        d["version"] = json!(1);
        for (k, empty) in [("own", json!([])), ("peers", json!({})), ("accounts", json!({})), ("authorities", json!([]))] {
            let ok = if empty.is_array() { d[k].is_array() } else { d[k].is_object() };
            if !ok {
                d[k] = empty;
            }
        }
        *guard = Some(d);
    }
    let d = guard.as_mut().expect("loaded");
    let out = f(d);
    if save {
        let text = serde_json::to_vec_pretty(d)?;
        let path = file(app);
        crate::store::write_atomic(&path, &text)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(out)
}

fn secrets(app: &AppHandle) -> Option<std::sync::Arc<crate::secrets::Secrets>> {
    app.state::<crate::state::App>().store().ok().map(|s| s.secrets().clone())
}

/// Lower-case, trimmed e-mail address, or "" when it is none.
pub fn norm_email(email: &str) -> String {
    let e = email.trim().to_lowercase();
    let ok = e.len() <= 320 && e.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !d.contains('@')) && !e.chars().any(char::is_whitespace);
    if ok { e } else { String::new() }
}

/* ------------------------------------------------------------------ */
/* Own keys                                                            */
/* ------------------------------------------------------------------ */

/// An own key without its secret (safe for the window).
fn public_view(k: &Value) -> Value {
    let mut v = k.clone();
    let has = k["secret"].as_str().is_some_and(|s| !s.is_empty());
    if let Some(o) = v.as_object_mut() {
        o.remove("secret");
        o.insert("hasSecret".into(), json!(has));
    }
    v
}

/// The own keys, optionally of one account and/or type (without secrets).
pub fn own_keys(app: &AppHandle, account: Option<&str>, kind: Option<&str>) -> Vec<Value> {
    with(app, false, |d| {
        d["own"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|k| account.is_none_or(|a| k["accountId"] == a) && kind.is_none_or(|t| k["type"] == t))
            .map(public_view)
            .collect()
    })
    .unwrap_or_default()
}

/// One own key (without secret).
pub fn own_key(app: &AppHandle, id: &str) -> Option<Value> {
    with(app, false, |d| d["own"].as_array().into_iter().flatten().find(|k| k["id"] == id).map(public_view)).ok().flatten()
}

/// The secret part of an own key, unsealed ("" when unavailable).
pub fn own_secret(app: &AppHandle, id: &str) -> String {
    let sealed = with(app, false, |d| d["own"].as_array().into_iter().flatten().find(|k| k["id"] == id).and_then(|k| k["secret"].as_str().map(str::to_string)))
        .ok()
        .flatten()
        .unwrap_or_default();
    if sealed.is_empty() {
        return String::new();
    }
    secrets(app).map(|s| s.decrypt(&sealed)).unwrap_or_default()
}

/// Add an own key; one with the same fingerprint for the same account is replaced.
pub fn add_own(app: &AppHandle, entry: &Value, secret_plain: &str) -> ApiResult<Value> {
    let sealed = if secret_plain.is_empty() { String::new() } else { secrets(app).map(|s| s.encrypt(secret_plain)).unwrap_or_default() };
    with(app, true, |d| {
        let kind = if entry["type"] == "smime" { "smime" } else { "pgp" };
        let account = entry["accountId"].as_str().unwrap_or_default();
        let fp = entry["fingerprint"].as_str().unwrap_or_default().to_lowercase();
        let mut emails: Vec<String> = Vec::new();
        for e in entry["emails"].as_array().into_iter().flatten().filter_map(Value::as_str).map(norm_email).filter(|e| !e.is_empty()) {
            if !emails.contains(&e) {
                emails.push(e);
            }
        }
        let own = d["own"].as_array_mut().expect("own");
        let old = own.iter().position(|k| k["accountId"] == account && k["type"] == kind && k["fingerprint"] == fp.as_str());
        let id = old.and_then(|i| own[i]["id"].as_str().map(str::to_string)).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let k = json!({
            "id": id, "type": kind, "accountId": account, "emails": emails, "fingerprint": fp,
            "label": entry["label"].as_str().unwrap_or_default().chars().take(500).collect::<String>(),
            "algorithm": entry["algorithm"].as_str().unwrap_or_default().chars().take(100).collect::<String>(),
            "created": entry["created"].as_str().map(str::to_string).unwrap_or_else(now_iso),
            "expires": entry["expires"].clone(),
            "publicKey": entry["publicKey"].as_str().unwrap_or_default(),
            "chain": entry["chain"].as_array().cloned().unwrap_or_default(),
            "secret": sealed,
        });
        match old {
            Some(i) => own[i] = k.clone(),
            None => own.push(k.clone()),
        }
        public_view(&k)
    })
}

/// Remove an own key.
pub fn remove_own(app: &AppHandle, id: &str) -> ApiResult<()> {
    with(app, true, |d| d["own"].as_array_mut().expect("own").retain(|k| k["id"] != id))
}

/// The own key used for an account and type: the newest one that has not
/// expired, else the newest one at all.
pub fn active_own(app: &AppHandle, account: &str, kind: &str) -> Option<Value> {
    with(app, false, |d| {
        let list: Vec<&Value> = d["own"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|k| k["accountId"] == account && k["type"] == kind && k["secret"].as_str().is_some_and(|s| !s.is_empty()))
            .collect();
        let now = now_iso();
        let valid: Vec<&Value> = list.iter().copied().filter(|k| k["expires"].as_str().is_none_or(|e| e > now.as_str())).collect();
        let pool = if valid.is_empty() { list } else { valid };
        pool.into_iter().max_by(|a, b| a["created"].as_str().unwrap_or_default().cmp(b["created"].as_str().unwrap_or_default())).map(public_view)
    })
    .ok()
    .flatten()
}

/* ------------------------------------------------------------------ */
/* Keys of other people                                                */
/* ------------------------------------------------------------------ */

/// Keys known for an address: `{ pgp?, smime? }`.
pub fn peer(app: &AppHandle, email: &str) -> Value {
    let e = norm_email(email);
    if e.is_empty() {
        return json!({});
    }
    with(app, false, |d| d["peers"].get(&e).cloned().unwrap_or_else(|| json!({}))).unwrap_or_else(|_| json!({}))
}

/// All addresses with keys: `[{ email, pgp?, smime? }]`, sorted.
pub fn list_peers(app: &AppHandle) -> Vec<Value> {
    with(app, false, |d| {
        let mut out: Vec<Value> = d["peers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, p)| p.get("pgp").is_some() || p.get("smime").is_some())
            .map(|(email, p)| {
                let mut v = p.clone();
                v["email"] = json!(email);
                v
            })
            .collect();
        out.sort_by(|a, b| a["email"].as_str().cmp(&b["email"].as_str()));
        out
    })
    .unwrap_or_default()
}

/// Store the key of another person. A key the user marked as verified is
/// not replaced silently by a different one from Autocrypt or a server:
/// only "import" (the user's own choice) replaces it. The same key only
/// gets its dates refreshed. Returns whether something changed.
pub fn set_peer(app: &AppHandle, email: &str, kind: &str, entry: &Value) -> bool {
    let e = norm_email(email);
    if e.is_empty() || (kind != "pgp" && kind != "smime") {
        return false;
    }
    let fp = entry["fingerprint"].as_str().unwrap_or_default().to_lowercase();
    let source = entry["source"].as_str().filter(|s| SOURCES.contains(s)).unwrap_or("import").to_string();
    let seen = entry["seen"].as_str().map(str::to_string).unwrap_or_else(now_iso);
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    // Decide without saving first; save only on a change.
    let change = with(app, false, |d| {
        let old = d["peers"].get(&e).and_then(|p| p.get(kind)).cloned();
        if let Some(old) = &old
            && old["fingerprint"] == fp.as_str()
        {
            let mut new = old.clone();
            let mut dirty = false;
            if seen > s(&old["seen"]) {
                new["seen"] = json!(seen);
                dirty = true;
            }
            if entry["preferEncrypt"].as_str().is_some_and(|p| !p.is_empty()) && entry["preferEncrypt"] != old["preferEncrypt"] {
                new["preferEncrypt"] = entry["preferEncrypt"].clone();
                dirty = true;
            }
            // A newer copy of the same key (new expiry date, new subkey).
            if entry["publicKey"].as_str().is_some_and(|k| !k.is_empty()) && entry["publicKey"] != old["publicKey"] && s(&entry["expires"]) >= s(&old["expires"]) {
                new["publicKey"] = entry["publicKey"].clone();
                new["expires"] = entry["expires"].clone();
                dirty = true;
            }
            return dirty.then_some(new);
        }
        if let Some(old) = &old {
            if old["verified"] == true && source != "import" {
                return None;
            }
            // Autocrypt: an older message must not replace a key seen in a newer one.
            if source == "autocrypt" && old["source"] == "autocrypt" && seen < s(&old["seen"]) {
                return None;
            }
        }
        let mut k = json!({
            "publicKey": s(&entry["publicKey"]), "fingerprint": fp, "source": source,
            "label": s(&entry["label"]).chars().take(500).collect::<String>(),
            "expires": entry["expires"].clone(), "firstSeen": now_iso(), "seen": seen, "verified": false,
        });
        if let Some(i) = entry["issuer"].as_str().filter(|i| !i.is_empty()) {
            k["issuer"] = json!(i.chars().take(500).collect::<String>());
        }
        if let Some(p) = entry["preferEncrypt"].as_str().filter(|p| !p.is_empty()) {
            k["preferEncrypt"] = json!(p);
        }
        Some(k)
    })
    .ok()
    .flatten();
    let Some(k) = change else { return false };
    with(app, true, |d| {
        let peers = d["peers"].as_object_mut().expect("peers");
        let p = peers.entry(e).or_insert_with(|| json!({}));
        p[kind] = k;
    })
    .is_ok()
}

/// Remove the key of a person (one type).
pub fn remove_peer(app: &AppHandle, email: &str, kind: &str) -> ApiResult<()> {
    let e = norm_email(email);
    with(app, true, |d| {
        let peers = d["peers"].as_object_mut().expect("peers");
        if let Some(p) = peers.get_mut(&e).and_then(Value::as_object_mut) {
            p.remove(kind);
            if !p.contains_key("pgp") && !p.contains_key("smime") {
                peers.remove(&e);
            }
        }
    })
}

/// Mark a person's key as verified (fingerprint compared) or not.
pub fn set_verified(app: &AppHandle, email: &str, kind: &str, verified: bool) -> ApiResult<()> {
    let e = norm_email(email);
    with(app, true, |d| {
        if let Some(k) = d["peers"].get_mut(&e).and_then(|p| p.get_mut(kind)) {
            k["verified"] = json!(verified);
        }
    })
}

/* ------------------------------------------------------------------ */
/* Preferences per account                                             */
/* ------------------------------------------------------------------ */

fn prefs_of(p: &Value) -> Value {
    let encrypt = p["encrypt"].as_str().filter(|e| ["auto", "always", "never"].contains(e)).unwrap_or("auto");
    json!({
        "sign": p["sign"].as_bool().unwrap_or(false),
        "encrypt": encrypt,
        "method": if p["method"] == "smime" { "smime" } else { "pgp" },
    })
}

/// Preferences of an account (defaults filled in).
pub fn account_prefs(app: &AppHandle, account: &str) -> Value {
    with(app, false, |d| prefs_of(&d["accounts"][account])).unwrap_or_else(|_| prefs_of(&Value::Null))
}

/// Change the preferences of an account.
pub fn set_account_prefs(app: &AppHandle, account: &str, prefs: &Value) -> ApiResult<Value> {
    let exists = app.state::<crate::state::App>().store()?.account(account).is_ok();
    if !exists {
        return Ok(account_prefs(app, account));
    }
    let cur = account_prefs(app, account);
    let next = json!({
        "sign": prefs["sign"].as_bool().unwrap_or(cur["sign"].as_bool().unwrap_or(false)),
        "encrypt": prefs["encrypt"].as_str().filter(|e| ["auto", "always", "never"].contains(e)).map_or(cur["encrypt"].clone(), |e| json!(e)),
        "method": match prefs["method"].as_str() { Some("smime") => json!("smime"), Some("pgp") => json!("pgp"), _ => cur["method"].clone() },
    });
    with(app, true, |d| d["accounts"][account] = next.clone())?;
    Ok(account_prefs(app, account))
}

/* ------------------------------------------------------------------ */
/* Certificate authorities the user trusts                             */
/* ------------------------------------------------------------------ */

/// `[{ fingerprint, pem, label, expires, added }]`
pub fn authorities(app: &AppHandle) -> Vec<Value> {
    with(app, false, |d| d["authorities"].as_array().cloned().unwrap_or_default()).unwrap_or_default()
}

/// Trust an authority (the same fingerprint is kept once). Returns whether it was added.
pub fn add_authority(app: &AppHandle, entry: &Value) -> ApiResult<bool> {
    let fp = entry["fingerprint"].as_str().unwrap_or_default().to_lowercase();
    let pem = entry["pem"].as_str().unwrap_or_default();
    if fp.is_empty() || pem.is_empty() {
        return Ok(false);
    }
    if authorities(app).iter().any(|a| a["fingerprint"] == fp.as_str()) {
        return Ok(false);
    }
    with(app, true, |d| {
        d["authorities"].as_array_mut().expect("authorities").push(json!({
            "fingerprint": fp, "pem": pem,
            "label": entry["label"].as_str().unwrap_or_default().chars().take(500).collect::<String>(),
            "expires": entry["expires"].clone(), "added": now_iso(),
        }));
    })?;
    Ok(true)
}

/// Stop trusting an authority.
pub fn remove_authority(app: &AppHandle, fingerprint: &str) -> ApiResult<()> {
    let fp = fingerprint.to_lowercase();
    with(app, true, |d| d["authorities"].as_array_mut().expect("authorities").retain(|a| a["fingerprint"] != fp.as_str()))
}
