//! Encryption and signatures of messages: the link between the key store
//! (keystore.rs), OpenPGP (pgp.rs), S/MIME (smime.rs with x509.rs,
//! pkcs12.rs and certcheck.rs), the MIME layers (mime.rs) and the mail
//! service.
//!
//! Reading: `unwrap` decrypts / checks a message, learns keys from it
//!          (Autocrypt headers, certificates of signed S/MIME messages) and
//!          describes the result for the reading pane.
//! Writing: `plan` tells the message window what is possible for its
//!          recipients (looking up missing OpenPGP keys in the Web Key
//!          Directory); `protect` signs / encrypts the finished message.
//! Keys:    the "crypto:*" channels behind the "Encryption" dialog.
//!
//! Decrypted content only lives in memory: the cache and the system search
//! keep the encrypted message as it came from the server.

pub mod asn1;
pub mod certcheck;
pub mod mime;
pub mod pgp;
pub mod pkcs12;
pub mod smime;
pub mod x509;

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use crate::keystore;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

fn fail(message: &str, code: &str) -> ApiError {
    ApiError::new(message, code)
}

fn settings(app: &AppHandle) -> Value {
    crate::mail::service::settings(app)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/* ------------------------------------------------------------------ */
/* Keys at hand                                                        */
/* ------------------------------------------------------------------ */

/// Secret keys of all own OpenPGP keys (any account may be addressed).
fn own_pgp_secrets(app: &AppHandle) -> Vec<String> {
    keystore::own_keys(app, None, Some("pgp")).iter().filter_map(|k| k["id"].as_str()).map(|id| keystore::own_secret(app, id)).filter(|s| !s.is_empty()).collect()
}

/// Own S/MIME keys: (key PEM, certificate PEM).
fn own_smime_keys(app: &AppHandle) -> Vec<(String, String)> {
    keystore::own_keys(app, None, Some("smime"))
        .iter()
        .filter_map(|k| {
            let secret = keystore::own_secret(app, k["id"].as_str()?);
            (!secret.is_empty()).then(|| (secret, k["publicKey"].as_str().unwrap_or_default().to_string()))
        })
        .collect()
}

/// Public OpenPGP keys known (others and own), to check signatures.
fn known_pgp_keys(app: &AppHandle) -> Vec<String> {
    let mut out: Vec<String> = keystore::list_peers(app).iter().filter_map(|p| p["pgp"]["publicKey"].as_str().map(str::to_string)).collect();
    out.extend(keystore::own_keys(app, None, Some("pgp")).iter().filter_map(|k| k["publicKey"].as_str().map(str::to_string)));
    out
}

/// Who owns a fingerprint: (emails, verified, own, label).
fn owner_of(app: &AppHandle, fingerprint: &str) -> Option<(Vec<String>, bool, bool, String)> {
    let fp = fingerprint.to_lowercase();
    if fp.is_empty() {
        return None;
    }
    let strs = |v: &Value| v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    if let Some(own) = keystore::own_keys(app, None, None).into_iter().find(|k| k["fingerprint"] == fp.as_str()) {
        return Some((strs(&own["emails"]), true, true, own["label"].as_str().unwrap_or_default().to_string()));
    }
    let (mut emails, mut verified, mut label) = (Vec::new(), false, String::new());
    for p in keystore::list_peers(app) {
        for kind in ["pgp", "smime"] {
            if p[kind]["fingerprint"] == fp.as_str() {
                emails.push(p["email"].as_str().unwrap_or_default().to_string());
                verified |= p[kind]["verified"] == true;
                if label.is_empty() {
                    label = p[kind]["label"].as_str().unwrap_or_default().to_string();
                }
            }
        }
    }
    (!emails.is_empty()).then_some((emails, verified, false, label))
}

/* ------------------------------------------------------------------ */
/* Reading                                                             */
/* ------------------------------------------------------------------ */

/// Description of OpenPGP signature results for the reading pane.
fn describe_pgp(app: &AppHandle, results: &[pgp::SigResult], from: &str) -> Value {
    // A good signature wins over others (e.g. one of two signers unknown).
    let Some(r) = results.iter().find(|x| x.valid == Some(true)).or_else(|| results.iter().find(|x| x.valid == Some(false))).or(results.first()) else {
        return Value::Null;
    };
    let owner = owner_of(app, &r.fingerprint);
    let key = r.key.as_deref().and_then(|k| pgp::read_public(k).ok());
    let mut emails = owner.as_ref().map(|o| o.0.clone()).unwrap_or_default();
    if emails.is_empty()
        && let Some(k) = &key
    {
        emails = pgp::emails_of(k);
    }
    let label = owner
        .as_ref()
        .map(|o| o.3.clone())
        .filter(|l| !l.is_empty())
        .or_else(|| key.as_ref().and_then(|k| k.details.users.first().map(|u| String::from_utf8_lossy(u.id.id()).into_owned())))
        .unwrap_or_default();
    let f = from.to_lowercase();
    json!({
        "type": "pgp",
        "status": match r.valid { Some(true) => "good", Some(false) => "bad", None => "unknown" },
        "fingerprint": r.fingerprint, "keyId": r.key_id, "emails": emails, "label": label,
        "verified": owner.as_ref().is_some_and(|o| o.1), "own": owner.as_ref().is_some_and(|o| o.2),
        "fromMatch": !f.is_empty() && emails.contains(&f),
    })
}

/// Check an S/MIME signature completely: the signature (smime.rs), then
/// the signer's certificate (certcheck.rs): chain up to a root of the
/// system or one the user trusts, downloading missing intermediates, and
/// revocation when "check certificates online" is on.
async fn check_smime_signature(app: &AppHandle, der: &[u8], content: Option<&[u8]>) -> (smime::Verified, Value) {
    let extra: Vec<x509::Cert> = keystore::authorities(app).iter().filter_map(|a| x509::Cert::parse(a["pem"].as_str().unwrap_or_default().as_bytes()).ok()).collect();
    let mut res = smime::verify(der, content, &extra);
    let mut revocation = json!({ "revocation": "off", "revokedAt": null, "revokedReason": "" });
    if res.status != "good" || res.cert_pem.is_empty() || res.reason == "expired" {
        return (res, revocation);
    }
    let online = settings(app)["certOnlineCheck"] != false;
    let chk = certcheck::check(&res.cert_pem, &res.pool, &extra, online).await;
    res.trusted = chk.trusted;
    res.reason = chk.reason.clone();
    revocation = json!({ "revocation": chk.revocation, "revokedAt": chk.revoked_at, "revokedReason": chk.revoked_reason });
    // A revoked certificate makes the signature worthless: whoever had the
    // key may have signed it.
    if chk.reason == "revoked" {
        res.status = "bad".into();
    }
    (res, revocation)
}

/// Description of an S/MIME signature; the signer's certificate is kept
/// (that is how S/MIME users exchange their keys).
fn describe_smime(app: &AppHandle, res: &smime::Verified, revocation: &Value, from: &str, date: &str) -> Value {
    let f = from.to_lowercase();
    let signer = res.signer.clone().unwrap_or(Value::Null);
    let emails: Vec<String> = signer["emails"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    if res.status == "good" && !signer.is_null() && !res.cert_pem.is_empty() {
        for email in &emails {
            keystore::set_peer(
                app,
                email,
                "smime",
                &json!({
                    "publicKey": res.cert_pem, "fingerprint": signer["fingerprint"], "source": "message",
                    "label": signer["label"], "issuer": signer["issuer"], "expires": signer["expires"],
                    "seen": if date.is_empty() { crate::mail::mime::now_iso() } else { date.to_string() },
                }),
            );
        }
    }
    let owner = owner_of(app, signer["fingerprint"].as_str().unwrap_or_default());
    json!({
        "type": "smime",
        "status": match res.status.as_str() { "good" => "good", "bad" => "bad", _ => "unknown" },
        "reason": res.reason, "fingerprint": signer["fingerprint"].as_str().unwrap_or_default(),
        "emails": emails, "label": signer["label"].as_str().unwrap_or_default(), "issuer": signer["issuer"].as_str().unwrap_or_default(),
        // Trusted: the chain leads to a known root, or the user verified it.
        "verified": res.trusted || owner.as_ref().is_some_and(|o| o.1),
        "trusted": res.trusted, "own": owner.as_ref().is_some_and(|o| o.2),
        "fromMatch": !f.is_empty() && emails.contains(&f), "signedAt": res.signed_at,
        "revocation": revocation["revocation"], "revokedAt": revocation["revokedAt"],
    })
}

/// The reading side for mime::unwrap.
struct Reader {
    app: AppHandle,
    from: String,
    date: String,
}

impl mime::Ctx for Reader {
    async fn pgp_decrypt(&self, armored: &str) -> ApiResult<(Vec<u8>, Value)> {
        let (data, sigs) = pgp::decrypt(armored.as_bytes(), &own_pgp_secrets(&self.app), &known_pgp_keys(&self.app))?;
        Ok((data, if sigs.is_empty() { Value::Null } else { describe_pgp(&self.app, &sigs, &self.from) }))
    }
    async fn pgp_verify(&self, data: &[u8], armored_signature: &str) -> Value {
        match pgp::verify_detached(data, armored_signature, &known_pgp_keys(&self.app)) {
            Ok(r) if !r.is_empty() => describe_pgp(&self.app, &r, &self.from),
            Ok(_) => json!({ "type": "pgp", "status": "unknown", "emails": [], "fromMatch": false }),
            Err(e) => json!({ "type": "pgp", "status": "unknown", "emails": [], "fromMatch": false, "reason": e.message }),
        }
    }
    async fn smime_decrypt(&self, der: &[u8]) -> ApiResult<Vec<u8>> {
        smime::decrypt(der, &own_smime_keys(&self.app))
    }
    async fn smime_verify(&self, der: &[u8], content: Option<&[u8]>) -> (Value, Option<Vec<u8>>) {
        let (res, revocation) = check_smime_signature(&self.app, der, content).await;
        (describe_smime(&self.app, &res, &revocation, &self.from, &self.date), res.content.clone())
    }
}

/// Is the message encrypted or signed (S/MIME or PGP/MIME)?
pub fn looks_protected(raw: &[u8]) -> bool {
    mime::looks_protected(raw)
}

/// Decrypt / check a message: (inner source, security description or
/// null when the message is not protected).
pub async fn unwrap(app: &AppHandle, raw: &[u8], from: &str, date: &str) -> (Vec<u8>, Value) {
    if !mime::looks_protected(raw) {
        return (raw.to_vec(), Value::Null);
    }
    let reader = Reader { app: app.clone(), from: from.to_lowercase(), date: date.to_string() };
    mime::unwrap(raw, &reader).await
}

/// Inline OpenPGP in a text body ("-----BEGIN PGP MESSAGE-----").
pub async fn unwrap_inline(app: &AppHandle, text: &str, from: &str) -> Option<(String, Value)> {
    if !text.contains("-----BEGIN PGP MESSAGE-----") && !text.contains("-----BEGIN PGP SIGNED MESSAGE-----") {
        return None;
    }
    match pgp::inline(text, &own_pgp_secrets(app), &known_pgp_keys(app)) {
        Ok(Some((plain, encrypted, sigs))) => {
            let signature = if sigs.is_empty() { Value::Null } else { describe_pgp(app, &sigs, from) };
            Some((plain, json!({ "encrypted": if encrypted { json!("pgp") } else { Value::Null }, "inline": true, "error": null, "signature": signature })))
        }
        Ok(None) => None,
        Err(e) => Some((
            text.to_string(),
            json!({ "encrypted": "pgp", "inline": true, "error": if e.code == "PGP_NO_KEY" { "noKey" } else { "decryptFailed" }, "errorDetail": e.message, "signature": null }),
        )),
    }
}

/// Learn the OpenPGP key of an Autocrypt header (only for the sender's own
/// address, never for an address of an own key).
pub async fn learn_autocrypt(app: &AppHandle, header: &str, from: &str, date: &str) {
    if settings(app)["autocrypt"] != true || header.is_empty() {
        return;
    }
    let Some((addr, prefer, keydata)) = pgp::parse_autocrypt(header) else { return };
    let f = from.to_lowercase();
    if addr != f || keystore::own_keys(app, None, None).iter().any(|k| k["emails"].as_array().is_some_and(|l| l.iter().any(|e| e == f.as_str()))) {
        return;
    }
    let Some(key) = pgp::read_keys(&keydata).ok().and_then(|l| l.into_iter().next()) else { return };
    if key.is_private() {
        return;
    }
    let public = key.public();
    let info = pgp::describe(&public, false);
    if info["revoked"] == true || info["canEncrypt"] != true {
        return;
    }
    let Ok(armored) = public.to_armored_string(Default::default()) else { return };
    keystore::set_peer(
        app,
        &f,
        "pgp",
        &json!({ "publicKey": armored, "fingerprint": info["fingerprint"], "source": "autocrypt", "preferEncrypt": prefer, "label": info["label"], "expires": info["expires"], "seen": date }),
    );
}

/// Public keys in the attachments of a message (application/pgp-keys or
/// .asc files with a key): [{ index, fingerprint, emails, label, known }].
/// `known` is filled in by `mark_known_keys`.
pub fn keys_in_attachments(list: &[crate::mail::mime::Attachment]) -> Value {
    let mut out = Vec::new();
    for (index, a) in list.iter().enumerate() {
        let kind = a.content_type.to_lowercase();
        let name = a.filename.to_lowercase();
        let named = [".asc", ".gpg", ".pgp", ".key"].iter().any(|e| name.ends_with(e)) && a.content.len() < 256 * 1024;
        if !(kind.starts_with("application/pgp-keys") || named) {
            continue;
        }
        if !kind.starts_with("application/pgp-keys") && !mime::l1(&a.content).contains("-----BEGIN PGP PUBLIC KEY BLOCK-----") {
            continue;
        }
        for key in pgp::read_keys(&a.content).unwrap_or_default().into_iter().filter(|k| !k.is_private()) {
            let info = pgp::describe(&key.public(), false);
            out.push(json!({ "index": index, "fingerprint": info["fingerprint"], "emails": info["emails"], "label": info["label"], "known": false }));
        }
    }
    json!(out)
}

/// Fill in "known" of keys_in_attachments' entries from the key store.
pub fn mark_known_keys(app: &AppHandle, keys: &mut Value) {
    for k in keys.as_array_mut().into_iter().flatten() {
        let fp = k["fingerprint"].clone();
        let known = k["emails"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|e| keystore::peer(app, e)["pgp"]["fingerprint"] == fp);
        k["known"] = json!(known);
    }
}

/* ------------------------------------------------------------------ */
/* Writing                                                             */
/* ------------------------------------------------------------------ */

/// Is a stored key of another person usable now (not expired)?
fn usable(k: &Value) -> bool {
    k["publicKey"].as_str().is_some_and(|p| !p.is_empty()) && k["expires"].as_str().is_none_or(|e| crate::mail::mime::ms_from_iso(e) > now_ms())
}

fn has_email(k: &Value, email: &str) -> bool {
    k["emails"].as_array().is_some_and(|l| l.iter().any(|e| e == email))
}

/// What the message window can do for its recipients.
pub async fn plan(app: &AppHandle, account: &str, recipients: &[String], lookup: bool) -> Value {
    let s = settings(app);
    let prefs = keystore::account_prefs(app, account);
    let own_pgp = keystore::active_own(app, account, "pgp");
    let own_smime = keystore::active_own(app, account, "smime");
    // S/MIME needs certificates that can receive (RSA or EC; Ed25519 only
    // signs) - the own one too, for the copy in "Sent".
    let own_smime_encrypt = own_smime.as_ref().is_some_and(|k| smime::can_encrypt_to(k["publicKey"].as_str().unwrap_or_default()));
    let smime_ok = |k: &Value| usable(k) && smime::can_encrypt_to(k["publicKey"].as_str().unwrap_or_default());
    let mut list: Vec<String> = Vec::new();
    for e in recipients.iter().map(|r| keystore::norm_email(r)).filter(|e| !e.is_empty()) {
        if !list.contains(&e) && list.len() < 200 {
            list.push(e);
        }
    }
    let (wkd, keyserver) = (s["wkdLookup"] == true, s["keyserverLookup"] == true);
    if lookup && own_pgp.is_some() && (wkd || keyserver) {
        // Missing keys are looked up (at most 20 at a time, in parallel).
        let missing: Vec<String> = list.iter().filter(|e| !usable(&keystore::peer(app, e)["pgp"])).take(20).cloned().collect();
        let found = futures_util::future::join_all(missing.iter().map(|e| pgp::lookup(e, wkd, keyserver))).await;
        for (email, f) in missing.iter().zip(found) {
            if let Some((public, info, source)) = f {
                keystore::set_peer(app, email, "pgp", &json!({ "publicKey": public, "fingerprint": info["fingerprint"], "source": source, "label": info["label"], "expires": info["expires"] }));
            }
        }
    }
    let own_of_account = keystore::own_keys(app, Some(account), None);
    let rows: Vec<Value> = list
        .iter()
        .map(|email| {
            let p = keystore::peer(app, email);
            // Writing to oneself: the own key counts.
            let me: Vec<&Value> = own_of_account.iter().filter(|k| has_email(k, email)).collect();
            json!({
                "email": email,
                "pgp": usable(&p["pgp"]) || me.iter().any(|k| k["type"] == "pgp"),
                "smime": smime_ok(&p["smime"]) || me.iter().any(|k| k["type"] == "smime" && smime::can_encrypt_to(k["publicKey"].as_str().unwrap_or_default())),
                "verified": p["pgp"]["verified"] == true || p["smime"]["verified"] == true,
                "source": p["pgp"]["source"].as_str().or(p["smime"]["source"].as_str()).unwrap_or_default(),
            })
        })
        .collect();
    let missing = |kind: &str| rows.iter().filter(|r| r[kind] != true).map(|r| r["email"].clone()).collect::<Vec<_>>();
    let all = |kind: &str| !rows.is_empty() && rows.iter().all(|r| r[kind] == true);
    let own = json!({ "pgp": own_pgp.is_some(), "smime": own_smime.is_some() });
    let can = json!({ "pgp": own_pgp.is_some() && all("pgp"), "smime": own_smime_encrypt && all("smime") });
    let order = if prefs["method"] == "smime" { ["smime", "pgp"] } else { ["pgp", "smime"] };
    let encrypt_method = order.iter().find(|m| can[**m] == true).map(|m| json!(m)).unwrap_or(Value::Null);
    let sign_method = order.iter().find(|m| own[**m] == true).map(|m| json!(m)).unwrap_or(Value::Null);
    json!({
        "own": own, "prefs": prefs, "recipients": rows,
        "pgp": { "canEncrypt": can["pgp"], "missing": missing("pgp") },
        "smime": { "canEncrypt": can["smime"], "missing": missing("smime") },
        "encryptMethod": encrypt_method, "signMethod": sign_method,
    })
}

/// The own public key of an address of the account (writing to oneself).
fn own_public_for(app: &AppHandle, account: &str, email: &str, kind: &str) -> String {
    keystore::own_keys(app, Some(account), Some(kind)).into_iter().find(|k| has_email(k, email)).and_then(|k| k["publicKey"].as_str().map(str::to_string)).unwrap_or_default()
}

/// Sign and/or encrypt a finished outgoing message. Drafts are encrypted
/// for the own key only and never signed.
pub async fn protect(app: &AppHandle, account: &str, raw: &[u8], security: &Value, recipients: &[String], draft: bool) -> ApiResult<Vec<u8>> {
    let sign = security["sign"] == true && !draft;
    let encrypt = security["encrypt"] == true;
    if !sign && !encrypt {
        return Ok(raw.to_vec());
    }
    let p = plan(app, account, if draft { &[] } else { recipients }, false).await;
    let method: String = if draft {
        match (p["own"]["pgp"] == true, p["own"]["smime"] == true) {
            (true, _) => "pgp".into(),
            (false, true) => "smime".into(),
            _ => return Err(fail("No own key to encrypt the draft with.", "CRYPTO_NO_OWN_KEY")),
        }
    } else if encrypt {
        match p["encryptMethod"].as_str() {
            Some(m) => m.to_string(),
            None => {
                if p["own"]["pgp"] != true && p["own"]["smime"] != true {
                    return Err(fail("No own key for encryption.", "CRYPTO_NO_OWN_KEY"));
                }
                let best = if p["own"]["pgp"] == true { &p["pgp"] } else { &p["smime"] };
                let list: Vec<String> = best["missing"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
                let mut e = fail(&format!("No key for: {}", list.join(", ")), "CRYPTO_MISSING_KEYS");
                let mut vars = serde_json::Map::new();
                vars.insert("list".into(), json!(list.join(", ")));
                e.vars = Some(vars);
                return Err(e);
            }
        }
    } else {
        p["signMethod"].as_str().map(str::to_string).ok_or_else(|| fail("No own key for signing.", "CRYPTO_NO_OWN_KEY"))?
    };
    let own = keystore::active_own(app, account, &method).ok_or_else(|| fail("No own key.", "CRYPTO_NO_OWN_KEY"))?;
    let secret = keystore::own_secret(app, own["id"].as_str().unwrap_or_default());
    let own_public = own["publicKey"].as_str().unwrap_or_default().to_string();
    let mut emails: Vec<String> = Vec::new();
    if !draft {
        for e in recipients.iter().map(|r| keystore::norm_email(r)).filter(|e| !e.is_empty()) {
            if !emails.contains(&e) {
                emails.push(e);
            }
        }
    }
    let others = |kind: &str| -> Vec<String> {
        emails
            .iter()
            .map(|e| keystore::peer(app, e)[kind]["publicKey"].as_str().map(str::to_string).filter(|k| !k.is_empty()).unwrap_or_else(|| own_public_for(app, account, e, kind)))
            .filter(|k| !k.is_empty())
            .collect()
    };
    let mut o = mime::Protect {
        method: method.clone(),
        sign,
        encrypt,
        protect_subject: encrypt && settings(app)["protectSubject"] == true,
        pgp_secret: String::new(),
        pgp_publics: Vec::new(),
        smime_key: String::new(),
        smime_cert: String::new(),
        smime_chain: Vec::new(),
        smime_certs: Vec::new(),
    };
    if method == "pgp" {
        o.pgp_secret = secret;
        o.pgp_publics = std::iter::once(own_public).chain(others("pgp")).collect();
    } else {
        o.smime_key = secret;
        o.smime_cert = own_public.clone();
        o.smime_chain = own["chain"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        o.smime_certs = std::iter::once(own_public).chain(others("smime")).collect();
    }
    let raw = raw.to_vec();
    tokio::task::spawn_blocking(move || mime::protect(&raw, &o)).await.map_err(|e| ApiError::msg(e.to_string()))?
}

/// Value of the Autocrypt header for a sender address, or "". Only when
/// the account has an own OpenPGP key that contains the address.
pub async fn autocrypt_for(app: &AppHandle, account: &str, from: &str) -> String {
    if settings(app)["autocrypt"] != true {
        return String::new();
    }
    let f = from.to_lowercase();
    match keystore::active_own(app, account, "pgp") {
        Some(own) if has_email(&own, &f) => pgp::autocrypt_header(&f, own["publicKey"].as_str().unwrap_or_default(), true),
        _ => String::new(),
    }
}

/* ------------------------------------------------------------------ */
/* Key management (the "Encryption" dialog)                            */
/* ------------------------------------------------------------------ */

/// Addresses of an account: its own and those of its identities.
fn account_emails(account: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let all = std::iter::once(account["email"].as_str().unwrap_or_default()).chain(account["identities"].as_array().into_iter().flatten().filter_map(|i| i["email"].as_str()));
    for e in all.map(keystore::norm_email).filter(|e| !e.is_empty()) {
        if !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

fn account_of(app: &AppHandle, id: &str) -> ApiResult<Value> {
    app.state::<crate::state::App>().store()?.account(id).map_err(|_| fail("Unknown account", "NO_ACCOUNT"))
}

/// Everything the dialog shows for an account.
fn overview(app: &AppHandle, account: &str) -> Value {
    let own: Vec<Value> = keystore::own_keys(app, Some(account), None)
        .into_iter()
        .map(|mut k| {
            let kind = k["type"].as_str().unwrap_or_default().to_string();
            let active = keystore::active_own(app, account, &kind).is_some_and(|a| a["id"] == k["id"]);
            if let Some(o) = k.as_object_mut() {
                o.remove("publicKey");
                o.remove("chain");
                o.insert("active".into(), json!(active));
            }
            k
        })
        .collect();
    let available = app.state::<crate::state::App>().store().map(|s| s.secrets().available()).unwrap_or(false);
    json!({ "own": own, "prefs": keystore::account_prefs(app, account), "encryptionAvailable": available })
}

/// Create a new OpenPGP key for an account.
fn generate_pgp(app: &AppHandle, account: &str) -> ApiResult<Value> {
    let acc = account_of(app, account)?;
    let (public, secret, info) = pgp::generate(acc["name"].as_str().unwrap_or_default(), &account_emails(&acc))?;
    let mut entry = info;
    entry["type"] = json!("pgp");
    entry["accountId"] = json!(account);
    entry["publicKey"] = json!(public);
    let out = keystore::add_own(app, &entry, &secret)?;
    pgp::clear_parsed();
    Ok(out)
}

/// Import an own secret key: OpenPGP (GnuPG, Thunderbird, Proton ...) or
/// S/MIME (.p12/.pfx).
fn import_own(app: &AppHandle, account: &str, file: &PathBuf, password: &str) -> ApiResult<Value> {
    let buf = std::fs::read(file)?;
    let is_p12 = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("p12") || e.eq_ignore_ascii_case("pfx"));
    let out = if is_p12 {
        let r = smime::import_p12(&buf, password)?;
        let entry = json!({
            "type": "smime", "accountId": account, "fingerprint": r.info["fingerprint"], "emails": r.info["emails"],
            "label": format!("{} ({})", r.info["label"].as_str().unwrap_or_default(), r.info["issuer"].as_str().unwrap_or_default()),
            "algorithm": r.info["algorithm"], "created": r.info["created"], "expires": r.info["expires"],
            "publicKey": r.cert_pem, "chain": r.chain,
        });
        keystore::add_own(app, &entry, &r.key_pem)?
    } else {
        let secret = pgp::read_keys(&buf)
            .unwrap_or_default()
            .into_iter()
            .find_map(|k| match k {
                pgp::Key::Secret(s) => Some(s),
                pgp::Key::Public(_) => None,
            })
            .ok_or_else(|| fail("The file contains no secret OpenPGP key.", "PGP_NOT_SECRET"))?;
        let (public, secret, info) = pgp::unlock_secret(secret, password)?;
        let mut entry = info;
        entry["type"] = json!("pgp");
        entry["accountId"] = json!(account);
        entry["publicKey"] = json!(public);
        keystore::add_own(app, &entry, &secret)?
    };
    pgp::clear_parsed();
    Ok(out)
}

/// File name base of a key: its first address.
fn base_name(k: &Value) -> String {
    let e = k["emails"][0].as_str().unwrap_or("key");
    e.chars().map(|c| if c.is_alphanumeric() || "._@-".contains(c) { c } else { '_' }).collect()
}

fn short_fp(k: &Value) -> String {
    let fp = k["fingerprint"].as_str().unwrap_or_default().to_uppercase();
    fp[fp.len().saturating_sub(8)..].to_string()
}

/// The public part of an own key (to send or publish): (name, data).
fn export_public(app: &AppHandle, id: &str) -> ApiResult<(String, Vec<u8>)> {
    let k = keystore::own_key(app, id).ok_or_else(|| fail("Unknown key", "NO_KEY"))?;
    let public = k["publicKey"].as_str().unwrap_or_default();
    if k["type"] == "pgp" {
        return Ok((format!("{}-{}.asc", base_name(&k), short_fp(&k)), public.as_bytes().to_vec()));
    }
    let chain: String = k["chain"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    Ok((format!("{}.pem", base_name(&k)), format!("{public}{chain}").into_bytes()))
}

/// Backup of an own secret key, protected with a passphrase: (name, data).
fn export_secret(app: &AppHandle, id: &str, passphrase: &str) -> ApiResult<(String, Vec<u8>)> {
    let k = keystore::own_key(app, id).ok_or_else(|| fail("Unknown key", "NO_KEY"))?;
    if passphrase.chars().count() < 8 {
        return Err(fail("The passphrase is too short.", "PGP_PASSPHRASE_SHORT"));
    }
    let secret = keystore::own_secret(app, id);
    if k["type"] == "pgp" {
        return Ok((format!("{}-{}-secret.asc", base_name(&k), short_fp(&k)), pgp::backup(&secret, passphrase)?.into_bytes()));
    }
    // S/MIME: a .p12 file again (AES-256, as current programs expect).
    let mut certs = vec![k["publicKey"].as_str().unwrap_or_default().to_string()];
    certs.extend(k["chain"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
    Ok((format!("{}.p12", base_name(&k)), smime::to_p12(&secret, &certs, passphrase, &base_name(&k))?))
}

/// Import keys of other people: OpenPGP keys (.asc/.gpg) or certificates
/// (.pem/.crt/.cer). Each key is stored for its addresses.
pub fn import_peer_data(app: &AppHandle, buf: &[u8]) -> ApiResult<Vec<Value>> {
    let mut out = Vec::new();
    let text = mime::l1(buf);
    if text.contains("-----BEGIN CERTIFICATE-----") || (buf.first() == Some(&0x30) && !text[..text.len().min(100)].contains("PGP")) {
        for c in x509::read_certs(buf)? {
            let info = c.info();
            for email in c.emails() {
                keystore::set_peer(
                    app,
                    &email,
                    "smime",
                    &json!({ "publicKey": c.pem(), "fingerprint": c.fingerprint, "source": "import", "label": info["label"], "issuer": info["issuer"], "expires": info["expires"] }),
                );
                out.push(json!({ "email": email, "type": "smime", "fingerprint": c.fingerprint }));
            }
        }
        return Ok(out);
    }
    for key in pgp::read_keys(buf).unwrap_or_default() {
        let public = key.public();
        let info = pgp::describe(&public, false);
        let Ok(armored) = public.to_armored_string(Default::default()) else { continue };
        for email in pgp::emails_of(&public) {
            keystore::set_peer(app, &email, "pgp", &json!({ "publicKey": armored, "fingerprint": info["fingerprint"], "source": "import", "label": info["label"], "expires": info["expires"] }));
            out.push(json!({ "email": email, "type": "pgp", "fingerprint": info["fingerprint"] }));
        }
    }
    if out.is_empty() {
        return Err(fail("The file contains no key or certificate with an e-mail address.", "NO_KEYS_FOUND"));
    }
    pgp::clear_parsed();
    Ok(out)
}

/// Authority certificates in a file: only certificates of authorities
/// (basic constraints "CA") count. Never called for message attachments:
/// trusting an authority is a decision the user makes with a file of
/// their own.
fn read_authorities(buf: &[u8]) -> ApiResult<Vec<Value>> {
    let out: Vec<Value> = x509::read_certs(buf)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.is_ca)
        .map(|c| {
            let info = c.info();
            let label = info["label"].as_str().filter(|l| !l.is_empty()).map(str::to_string).unwrap_or_else(|| info["subject"].as_str().unwrap_or_default().to_string());
            json!({ "fingerprint": c.fingerprint, "label": label, "issuer": info["issuer"], "expires": info["expires"], "selfSigned": c.issued_by(&c), "pem": c.pem() })
        })
        .collect();
    if out.is_empty() {
        return Err(fail("The file contains no certificate of an authority.", "NO_CA_FOUND"));
    }
    Ok(out)
}

/// The authorities the user trusts, for the dialog (without certificates).
fn authorities(app: &AppHandle) -> Value {
    json!(keystore::authorities(app)
        .iter()
        .map(|a| {
            let issuer = x509::Cert::parse(a["pem"].as_str().unwrap_or_default().as_bytes()).map(|c| c.info()["issuer"].clone()).unwrap_or(json!(""));
            json!({ "fingerprint": a["fingerprint"], "label": a["label"], "expires": a["expires"], "added": a["added"], "issuer": issuer })
        })
        .collect::<Vec<_>>())
}

/// Keys of other people for the dialog (without the key data).
fn peers(app: &AppHandle, emails: Option<Vec<String>>) -> Value {
    let only: Option<Vec<String>> = emails.map(|l| l.iter().map(|e| keystore::norm_email(e)).collect());
    let view = |k: &Value| {
        if k.is_null() {
            return Value::Null;
        }
        let mut v = k.clone();
        if let Some(o) = v.as_object_mut() {
            o.remove("publicKey");
            o.insert("usable".into(), json!(usable(k)));
        }
        v
    };
    json!(keystore::list_peers(app)
        .iter()
        .filter(|p| only.as_ref().is_none_or(|o| o.iter().any(|e| p["email"] == e.as_str())))
        .map(|p| json!({ "email": p["email"], "pgp": view(&p["pgp"]), "smime": view(&p["smime"]) }))
        .collect::<Vec<_>>())
}

/* ------------------------------------------------------------------ */
/* Channels                                                            */
/* ------------------------------------------------------------------ */

/// Files chosen in a dialog; the window only gets a token.
static KEY_FILES: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);
/// Authorities read from a file, waiting for the user's confirmation.
static PENDING_AUTHORITIES: Mutex<Option<HashMap<String, Vec<Value>>>> = Mutex::new(None);

async fn write_file(ctx: &Ctx, name: &str, data: &[u8], private: bool) -> ApiResult<Value> {
    let Some(path) = crate::system::save_dialog(ctx, name, None).await else { return Ok(json!(false)) };
    crate::store::write_atomic(&path, data)?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let _ = private;
    Ok(json!(true))
}

pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult<Value> {
    let app = &ctx.app;
    match channel {
        "crypto:overview" => Ok(overview(app, &ctx.str(0))),
        "crypto:generate" => {
            let (app2, id) = (app.clone(), ctx.str(0));
            tokio::task::spawn_blocking(move || generate_pgp(&app2, &id)).await.map_err(|e| ApiError::msg(e.to_string()))?
        }
        "crypto:setPrefs" => keystore::set_account_prefs(app, &ctx.str(0), ctx.arg(1)),
        "crypto:removeOwn" => {
            keystore::remove_own(app, &ctx.str(0))?;
            pgp::clear_parsed();
            Ok(Value::Null)
        }
        "crypto:pickOwn" => {
            let Some(file) = crate::system::open_dialog(ctx, Some(("OpenPGP / S/MIME", &["asc", "gpg", "pgp", "key", "p12", "pfx"]))).await else { return Ok(Value::Null) };
            let token = uuid::Uuid::new_v4().to_string();
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let kind = if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("p12") || e.eq_ignore_ascii_case("pfx")) { "smime" } else { "pgp" };
            KEY_FILES.lock().get_or_insert_with(HashMap::new).insert(token.clone(), file);
            Ok(json!({ "token": token, "name": name, "kind": kind }))
        }
        "crypto:importOwn" => {
            let file = KEY_FILES.lock().as_ref().and_then(|m| m.get(&ctx.str(1)).cloned()).ok_or_else(|| fail("No file chosen", "NO_KEYS_FOUND"))?;
            let (app2, account, password) = (app.clone(), ctx.str(0), ctx.str(2));
            let f = file.clone();
            let key = tokio::task::spawn_blocking(move || import_own(&app2, &account, &f, &password)).await.map_err(|e| ApiError::msg(e.to_string()))??;
            KEY_FILES.lock().as_mut().map(|m| m.remove(&ctx.str(1)));
            Ok(key)
        }
        "crypto:exportPublic" => {
            let (name, data) = export_public(app, &ctx.str(0))?;
            write_file(ctx, &name, &data, false).await
        }
        "crypto:exportSecret" => {
            let (app2, id, pass) = (app.clone(), ctx.str(0), ctx.str(1));
            let (name, data) = tokio::task::spawn_blocking(move || export_secret(&app2, &id, &pass)).await.map_err(|e| ApiError::msg(e.to_string()))??;
            write_file(ctx, &name, &data, true).await
        }
        "crypto:peers" => {
            let emails = ctx.arg(0).as_array().map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect());
            Ok(peers(app, emails))
        }
        "crypto:importPeers" => {
            let files = crate::system::open_dialog_many(ctx, Some(("OpenPGP / S/MIME", &["asc", "gpg", "pgp", "key", "pem", "crt", "cer", "der"]))).await;
            if files.is_empty() {
                return Ok(Value::Null);
            }
            let mut out = Vec::new();
            for f in files {
                out.extend(import_peer_data(app, &std::fs::read(&f)?)?);
            }
            Ok(json!(out))
        }
        "crypto:removePeer" => keystore::remove_peer(app, &ctx.str(0), &ctx.str(1)).map(|_| Value::Null),
        "crypto:verifyPeer" => keystore::set_verified(app, &ctx.str(0), &ctx.str(1), ctx.arg(2) == true).map(|_| Value::Null),
        "crypto:authorities" => Ok(authorities(app)),
        "crypto:pickAuthority" => {
            let Some(file) = crate::system::open_dialog(ctx, Some(("X.509", &["pem", "crt", "cer", "der"]))).await else { return Ok(Value::Null) };
            let list = read_authorities(&std::fs::read(&file)?)?;
            let token = uuid::Uuid::new_v4().to_string();
            let view: Vec<Value> = list
                .iter()
                .map(|a| {
                    let mut v = a.clone();
                    v.as_object_mut().map(|o| o.remove("pem"));
                    v
                })
                .collect();
            PENDING_AUTHORITIES.lock().get_or_insert_with(HashMap::new).insert(token.clone(), list);
            Ok(json!({ "token": token, "authorities": view }))
        }
        "crypto:trustAuthority" => {
            let list = PENDING_AUTHORITIES.lock().as_mut().and_then(|m| m.remove(&ctx.str(0))).ok_or_else(|| fail("No file chosen", "NO_CA_FOUND"))?;
            let mut added = 0;
            for a in &list {
                if keystore::add_authority(app, a)? {
                    added += 1;
                }
            }
            certcheck::clear_cache();
            Ok(json!(added))
        }
        "crypto:removeAuthority" => {
            keystore::remove_authority(app, &ctx.str(0))?;
            certcheck::clear_cache();
            Ok(Value::Null)
        }
        "crypto:plan" => {
            let recipients: Vec<String> = ctx.arg(1).as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            Ok(plan(app, &ctx.str(0), &recipients, ctx.arg(2) == true).await)
        }
        "crypto:importAttachmentKey" => {
            let index = ctx.arg(3).as_u64().unwrap_or(0) as usize;
            let (_, _, content) = crate::mail::service::get_attachment(app, &ctx.str(0), &ctx.str(1), ctx.arg(2), index).await?;
            Ok(json!(import_peer_data(app, &content)?))
        }
        _ => Err(ApiError::new(format!("Unknown channel {channel}"), "UNKNOWN_CHANNEL")),
    }
}
