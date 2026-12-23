//! OpenPGP, built on rpgp (the `pgp` crate, pure Rust, used by Delta Chat).
//!
//! * keys: create (Curve25519, the default of GnuPG and Thunderbird), read,
//!   import secret keys (asking for their passphrase once: Mails keeps them
//!   sealed with its master key instead), export a backup protected with a
//!   passphrase of the user's choice
//! * sign / verify detached signatures (PGP/MIME, RFC 3156)
//! * encrypt (optionally signed in the same step) / decrypt
//! * inline PGP ("-----BEGIN PGP MESSAGE-----" in the text) is read only
//! * Autocrypt (https://autocrypt.org/level1.html): the header that carries
//!   the own public key in every message, and reading it from others
//! * Web Key Directory (WKD): the key of an address is fetched over HTTPS
//!   from the address's own domain; optionally keys.openpgp.org (off by
//!   default: it learns the address)
//!
//! Everything works on bytes and armored text; the MIME structure is
//! handled by mime.rs, the storage by keystore.rs.

use crate::error::{ApiError, ApiResult};
use parking_lot::Mutex;
use pgp::composed::{
    ArmorOptions, CleartextSignedMessage, Deserializable, DetachedSignature, EncryptionCaps, KeyType, Message, MessageBuilder, PublicOrSecret,
    SecretKeyParamsBuilder, SignedPublicKey, SignedPublicSubKey, SignedSecretKey, SubkeyParamsBuilder,
};
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::packet::Signature;
use pgp::ser::Serialize;
use pgp::types::{KeyDetails, Password, PublicParams, SigningKey};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Error with a code that the window translates.
pub fn fail(message: &str, code: &str) -> ApiError {
    ApiError::new(message, code)
}

fn iso(t: SystemTime) -> String {
    let ms = t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/* ------------------------------------------------------------------ */
/* Reading keys                                                        */
/* ------------------------------------------------------------------ */

/// A key as read: public or secret.
pub enum Key {
    Public(SignedPublicKey),
    Secret(SignedSecretKey),
}

impl Key {
    pub fn public(&self) -> SignedPublicKey {
        match self {
            Key::Public(k) => k.clone(),
            Key::Secret(k) => k.to_public_key(),
        }
    }
    pub fn is_private(&self) -> bool {
        matches!(self, Key::Secret(_))
    }
}

/// Every key in a file or text (armored blocks one after the other, or binary).
pub fn read_keys(input: &[u8]) -> ApiResult<Vec<Key>> {
    let text = String::from_utf8_lossy(input);
    let mut out = Vec::new();
    let to_key = |k: PublicOrSecret| {
        if k.is_secret() {
            SignedSecretKey::try_from(k).map(Key::Secret).ok()
        } else {
            SignedPublicKey::try_from(k).map(Key::Public).ok()
        }
    };
    if text.contains("-----BEGIN PGP PUBLIC KEY BLOCK-----") || text.contains("-----BEGIN PGP PRIVATE KEY BLOCK-----") {
        // A file can hold several armored blocks one after the other.
        let re = regex::Regex::new(r"(?s)-----BEGIN PGP (PUBLIC|PRIVATE) KEY BLOCK-----.*?-----END PGP (PUBLIC|PRIVATE) KEY BLOCK-----").expect("regex");
        for m in re.find_iter(&text) {
            if let Ok((iter, _)) = PublicOrSecret::from_armor_many(m.as_str().as_bytes()) {
                out.extend(iter.filter_map(Result::ok).filter_map(to_key));
            }
        }
    } else if let Ok(iter) = PublicOrSecret::from_bytes_many(input) {
        out.extend(iter.filter_map(Result::ok).filter_map(to_key));
    }
    if out.is_empty() {
        return Err(fail("No OpenPGP key found.", "NO_KEYS_FOUND"));
    }
    Ok(out)
}

/// Parsed public keys by their armored text (parsing costs time).
static PARSED: Mutex<Option<HashMap<String, SignedPublicKey>>> = Mutex::new(None);

/// One public key from armored text (a secret key gives its public part).
pub fn read_public(armored: &str) -> ApiResult<SignedPublicKey> {
    if let Some(k) = PARSED.lock().as_ref().and_then(|m| m.get(armored)) {
        return Ok(k.clone());
    }
    let key = read_keys(armored.as_bytes())?.into_iter().next().ok_or_else(|| fail("No OpenPGP key found.", "NO_KEYS_FOUND"))?.public();
    let mut guard = PARSED.lock();
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 2000 {
        map.clear();
    }
    map.insert(armored.to_string(), key.clone());
    Ok(key)
}

/// One secret key from armored text.
pub fn read_secret(armored: &str) -> ApiResult<SignedSecretKey> {
    match read_keys(armored.as_bytes())?.into_iter().next() {
        Some(Key::Secret(k)) => Ok(k),
        _ => Err(fail("This is no secret key.", "PGP_NOT_SECRET")),
    }
}

/// Forget parsed keys (after the key store changed).
pub fn clear_parsed() {
    *PARSED.lock() = None;
}

/// E-mail addresses of a key's user IDs (lower case).
pub fn emails_of(key: &SignedPublicKey) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in &key.details.users {
        let id = String::from_utf8_lossy(u.id.id()).to_string();
        let email = match (id.rfind('<'), id.rfind('>')) {
            (Some(a), Some(b)) if a < b => id[a + 1..b].to_string(),
            _ if id.contains('@') && !id.contains(char::is_whitespace) => id.clone(),
            _ => String::new(),
        }
        .trim()
        .to_lowercase();
        if email.contains('@') && !out.contains(&email) {
            out.push(email);
        }
    }
    out
}

/// Readable algorithm of a key ("Ed25519", "RSA 4096", "ECDSA (P-256)").
fn algorithm_name(params: &PublicParams) -> String {
    use rsa::traits::PublicKeyParts;
    match params {
        PublicParams::RSA(p) => format!("RSA {}", p.key.size() * 8),
        PublicParams::EdDSALegacy(_) | PublicParams::Ed25519(_) => "Ed25519".into(),
        PublicParams::Ed448(_) => "Ed448".into(),
        PublicParams::ECDSA(p) => format!("ECDSA ({})", format!("{p:?}").split([' ', '{', '(']).next().unwrap_or("?")),
        PublicParams::DSA(_) => "DSA".into(),
        PublicParams::Elgamal(_) => "ElGamal".into(),
        other => format!("{other:?}").split([' ', '(', '{']).next().unwrap_or("?").to_string(),
    }
}

/// Newest self-signature of the primary key (from the user IDs).
fn primary_signature(key: &SignedPublicKey) -> Option<&Signature> {
    key.details.users.iter().flat_map(|u| u.signatures.iter()).max_by_key(|s| s.created().map(SystemTime::from).unwrap_or(UNIX_EPOCH))
}

/// Expiry of the primary key, if any.
fn expires_of(key: &SignedPublicKey) -> Option<SystemTime> {
    let created = SystemTime::from(key.primary_key.created_at());
    let sig = primary_signature(key)?;
    match sig.key_expiration_time()? {
        pgp::types::ExpirationDuration::Expiring { duration } => Some(created + Duration::from_secs(duration.get() as u64)),
        pgp::types::ExpirationDuration::NoExpiration => None,
    }
}

fn subkey_valid(s: &SignedPublicSubKey, now: SystemTime) -> bool {
    let Some(sig) = s.signatures.iter().max_by_key(|s| s.created().map(SystemTime::from).unwrap_or(UNIX_EPOCH)) else { return false };
    if sig.typ() == Some(pgp::packet::SignatureType::SubkeyRevocation) {
        return false;
    }
    match sig.key_expiration_time() {
        Some(pgp::types::ExpirationDuration::Expiring { duration }) => SystemTime::from(s.key.created_at()) + Duration::from_secs(duration.get() as u64) > now,
        _ => true,
    }
}

/// The subkey to encrypt to (or None: the primary key when it can encrypt).
pub fn encryption_subkey(key: &SignedPublicKey) -> Option<&SignedPublicSubKey> {
    let now = SystemTime::now();
    key.public_subkeys
        .iter()
        .filter(|s| {
            s.key.algorithm().can_encrypt()
                && s.signatures.iter().any(|sig| {
                    let f = sig.key_flags();
                    f.encrypt_comms() || f.encrypt_storage()
                })
                && subkey_valid(s, now)
        })
        .max_by_key(|s| SystemTime::from(s.key.created_at()))
}

fn can_encrypt(key: &SignedPublicKey) -> bool {
    encryption_subkey(key).is_some() || key.primary_key.algorithm().can_encrypt()
}

/// Description of a key for storage and display.
pub fn describe(key: &SignedPublicKey, is_private: bool) -> Value {
    let expires = expires_of(key);
    let label = key.details.users.first().map(|u| String::from_utf8_lossy(u.id.id()).to_string()).unwrap_or_default();
    json!({
        "fingerprint": hex(key.fingerprint().as_bytes()),
        "keyId": hex(key.legacy_key_id().as_ref()),
        "emails": emails_of(key),
        "label": label,
        "algorithm": algorithm_name(key.primary_key.public_params()),
        "created": iso(SystemTime::from(key.primary_key.created_at())),
        "expires": expires.map(iso),
        "expired": expires.is_some_and(|e| e < SystemTime::now()),
        "revoked": !key.details.revocation_signatures.is_empty(),
        "canEncrypt": can_encrypt(key),
        "isPrivate": is_private,
    })
}

fn armor_public(key: &SignedPublicKey) -> ApiResult<String> {
    key.to_armored_string(ArmorOptions::default()).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))
}
fn armor_secret(key: &SignedSecretKey) -> ApiResult<String> {
    key.to_armored_string(ArmorOptions::default()).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))
}

/* ------------------------------------------------------------------ */
/* Own keys                                                            */
/* ------------------------------------------------------------------ */

/// A new key pair (Ed25519 for signatures, Curve25519 for encryption, like
/// GnuPG and Thunderbird) for a name and the addresses of an account.
/// Without passphrase: Mails seals the secret key with its master key.
/// Returns (public armored, secret armored, description).
pub fn generate(name: &str, emails: &[String]) -> ApiResult<(String, String, Value)> {
    let mut list: Vec<String> = Vec::new();
    for e in emails.iter().map(|e| e.trim().to_lowercase()).filter(|e| !e.is_empty()) {
        if !list.contains(&e) {
            list.push(e);
        }
    }
    if list.is_empty() {
        return Err(fail("No e-mail address for the key.", "PGP_NO_EMAIL"));
    }
    let name: String = name.chars().take(200).collect::<String>().replace(['<', '>'], "");
    let uid = |e: &str| if name.trim().is_empty() { format!("<{e}>") } else { format!("{} <{e}>", name.trim()) };
    let err = |e: String| fail(&e, "PGP_ERROR");
    let mut enc = SubkeyParamsBuilder::default();
    enc.key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy)).can_sign(false).can_encrypt(EncryptionCaps::All).can_authenticate(false);
    let mut params = SecretKeyParamsBuilder::default();
    params
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(true)
        .can_encrypt(EncryptionCaps::None)
        .primary_user_id(uid(&list[0]))
        .user_ids(list[1..].iter().map(|e| uid(e)).collect())
        .preferred_symmetric_algorithms([SymmetricKeyAlgorithm::AES256, SymmetricKeyAlgorithm::AES128].into_iter().collect())
        .preferred_hash_algorithms([HashAlgorithm::Sha256, HashAlgorithm::Sha512].into_iter().collect())
        .subkeys(vec![enc.build().map_err(|e| err(e.to_string()))?]);
    let mut rng = rand::rng();
    let secret = params.build().map_err(|e| err(e.to_string()))?.generate(&mut rng).map_err(|e| err(e.to_string()))?;
    let public = secret.to_public_key();
    let info = describe(&public, false);
    Ok((armor_public(&public)?, armor_secret(&secret)?, info))
}

/// Prepare a secret key for storage: remove its passphrase (if it has one).
/// Fails with PGP_PASSPHRASE when the passphrase is wrong or missing.
pub fn unlock_secret(key: SignedSecretKey, passphrase: &str) -> ApiResult<(String, String, Value)> {
    let mut key = key;
    let pw = Password::from(passphrase);
    let locked = matches!(key.primary_key.secret_params(), pgp::types::SecretParams::Encrypted(_))
        || key.secret_subkeys.iter().any(|s| matches!(s.key.secret_params(), pgp::types::SecretParams::Encrypted(_)));
    if locked {
        if passphrase.is_empty() {
            return Err(fail("The secret key is protected with a passphrase.", "PGP_PASSPHRASE"));
        }
        key.primary_key.remove_password(&pw).map_err(|_| fail("Wrong passphrase.", "PGP_PASSPHRASE"))?;
        for s in &mut key.secret_subkeys {
            s.key.remove_password(&pw).map_err(|_| fail("Wrong passphrase.", "PGP_PASSPHRASE"))?;
        }
    }
    let public = key.to_public_key();
    let info = describe(&public, true);
    Ok((armor_public(&public)?, armor_secret(&key)?, info))
}

/// The secret key protected with a passphrase, as armored text for a
/// backup (it can be imported into GnuPG, Thunderbird, Proton ...).
pub fn backup(secret_armored: &str, passphrase: &str) -> ApiResult<String> {
    if passphrase.chars().count() < 8 {
        return Err(fail("The passphrase is too short.", "PGP_PASSPHRASE_SHORT"));
    }
    let mut key = read_secret(secret_armored)?;
    let mut rng = rand::rng();
    let pw = Password::from(passphrase);
    key.primary_key.set_password(&mut rng, &pw).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    for s in &mut key.secret_subkeys {
        s.key.set_password(&mut rng, &pw).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    }
    armor_secret(&key)
}

/* ------------------------------------------------------------------ */
/* Signing, encrypting, decrypting, verifying                          */
/* ------------------------------------------------------------------ */

/// The key that makes signatures: a valid signing subkey, else the primary key.
fn signing_key(key: &SignedSecretKey) -> &dyn SigningKey {
    let now = SystemTime::now();
    let sub = key.secret_subkeys.iter().find(|s| {
        let public = s.signed_public_key();
        s.key.algorithm().can_sign() && s.signatures.iter().any(|sig| sig.key_flags().sign()) && subkey_valid(&public, now)
    });
    match sub {
        Some(s) => &s.key,
        None => &key.primary_key,
    }
}

/// Detached signature of bytes (the canonical MIME part): (armored, micalg).
pub fn sign_detached(bytes: &[u8], secret_armored: &str) -> ApiResult<(String, String)> {
    let key = read_secret(secret_armored)?;
    let mut rng = rand::rng();
    let sig = DetachedSignature::sign_binary_data(&mut rng, &Box::new(signing_key(&key)), &Password::empty(), HashAlgorithm::Sha256, bytes)
        .map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    let armored = sig.to_armored_string(ArmorOptions::default()).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    Ok((armored, "pgp-sha256".into()))
}

/// Encrypt bytes for public keys (the sender's own key belongs in the
/// list, so the copy in "Sent" stays readable). With `secret_armored` the
/// message is also signed (one OpenPGP message, as Thunderbird does).
pub fn encrypt(bytes: &[u8], public_keys: &[String], secret_armored: &str) -> ApiResult<String> {
    let keys: Vec<SignedPublicKey> = public_keys.iter().map(|k| read_public(k)).collect::<ApiResult<_>>()?;
    let secret = if secret_armored.is_empty() { None } else { Some(read_secret(secret_armored)?) };
    let mut rng = rand::rng();
    let err = |e: pgp::errors::Error| fail(&e.to_string(), "PGP_ERROR");
    let mut builder = MessageBuilder::from_bytes("", bytes.to_vec()).seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    for k in &keys {
        match encryption_subkey(k) {
            Some(sub) => builder.encrypt_to_key(&mut rng, sub).map_err(err)?,
            None if k.primary_key.algorithm().can_encrypt() => builder.encrypt_to_key(&mut rng, &k.primary_key).map_err(err)?,
            None => return Err(fail("A recipient's key cannot encrypt.", "PGP_NO_KEY")),
        };
    }
    if let Some(s) = &secret {
        builder.sign(signing_key(s), Password::empty(), HashAlgorithm::Sha256);
    }
    builder.to_armored_string(&mut rng, ArmorOptions::default()).map_err(err)
}

/// Result of one signature: key id, validity (Some(false) wrong, None key
/// unknown), fingerprint of the verifying key.
#[derive(Clone, Debug)]
pub struct SigResult {
    pub key_id: String,
    pub valid: Option<bool>,
    pub fingerprint: String,
    /// Armored public key that verified it (from the given list).
    pub key: Option<String>,
    pub created: Option<String>,
}

fn issuer_ids(sig: &Signature) -> Vec<String> {
    let mut ids: Vec<String> = sig.issuer_key_id().iter().map(|k| hex(k.as_ref())).collect();
    for fp in sig.issuer_fingerprint() {
        let b = fp.as_bytes();
        if b.len() >= 8 {
            ids.push(hex(&b[b.len() - 8..]));
        }
    }
    ids
}

/// Do the key's id or one of its subkeys' ids match?
fn key_matches(key: &SignedPublicKey, ids: &[String]) -> bool {
    let own = std::iter::once(hex(key.legacy_key_id().as_ref())).chain(key.public_subkeys.iter().map(|s| hex(s.key.legacy_key_id().as_ref())));
    own.into_iter().any(|id| ids.contains(&id))
}

/// Check one signature over `data` against the known keys.
fn check_signature(sig: &Signature, verify: &dyn Fn(&SignedPublicKey) -> bool, keys: &[(String, SignedPublicKey)]) -> SigResult {
    let ids = issuer_ids(sig);
    let created = sig.created().map(|t| iso(SystemTime::from(t)));
    let key_id = ids.first().cloned().unwrap_or_default();
    for (armored, k) in keys.iter().filter(|(_, k)| ids.is_empty() || key_matches(k, &ids)) {
        let fp = hex(k.fingerprint().as_bytes());
        if verify(k) {
            return SigResult { key_id, valid: Some(true), fingerprint: fp, key: Some(armored.clone()), created };
        }
        if !ids.is_empty() {
            return SigResult { key_id, valid: Some(false), fingerprint: fp, key: Some(armored.clone()), created };
        }
    }
    // Unknown key: not "wrong", only "cannot check".
    SigResult { key_id, valid: None, fingerprint: String::new(), key: None, created }
}

/// Does `sig` over `data` verify with the key or one of its subkeys?
fn verify_with(sig: &Signature, key: &SignedPublicKey, data: &[u8]) -> bool {
    sig.verify(&key.primary_key, data).is_ok() || key.public_subkeys.iter().any(|s| sig.verify(&s.key, data).is_ok())
}

fn parse_many(list: &[String]) -> Vec<(String, SignedPublicKey)> {
    list.iter().filter_map(|a| read_public(a).ok().map(|k| (a.clone(), k))).collect()
}

/// Key ids a message is encrypted for.
fn recipients_of(input: &[u8]) -> Vec<String> {
    let Ok((msg, _)) = Message::from_armor(std::io::BufReader::new(std::io::Cursor::new(input.to_vec()))) else { return Vec::new() };
    match &msg {
        Message::Encrypted { esk, .. } => esk
            .iter()
            .filter_map(|e| match e {
                pgp::composed::Esk::PublicKeyEncryptedSessionKey(p) => p.id().ok().map(|id| hex(id.as_ref())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Decrypt an armored OpenPGP message with own secret keys; signatures
/// inside are checked against `public_keys`. Fails with PGP_NO_KEY when
/// none of the keys fits, PGP_DECRYPT otherwise.
pub fn decrypt(input: &[u8], secret_keys: &[String], public_keys: &[String]) -> ApiResult<(Vec<u8>, Vec<SigResult>)> {
    if secret_keys.is_empty() {
        return Err(fail("No own secret key.", "PGP_NO_KEY"));
    }
    let wanted = recipients_of(input);
    let keys: Vec<SignedSecretKey> = secret_keys
        .iter()
        .filter_map(|a| read_secret(a).ok())
        .filter(|k| {
            let ids: Vec<String> = std::iter::once(hex(k.legacy_key_id().as_ref())).chain(k.secret_subkeys.iter().map(|s| hex(s.key.legacy_key_id().as_ref()))).collect();
            wanted.is_empty() || wanted.iter().any(|w| ids.contains(w) || w == "0000000000000000")
        })
        .collect();
    if keys.is_empty() {
        return Err(fail("The message is not encrypted for any own key.", "PGP_NO_KEY"));
    }
    let failed = |e: pgp::errors::Error| fail(&format!("OpenPGP: {e}"), "PGP_DECRYPT");
    let (msg, _) = Message::from_armor(std::io::BufReader::new(std::io::Cursor::new(input.to_vec()))).map_err(failed)?;
    let pws: Vec<Password> = keys.iter().map(|_| Password::empty()).collect();
    let mut msg = msg.decrypt_with_keys(pws.iter().collect(), keys.iter().collect()).map_err(failed)?;
    if msg.is_compressed() {
        msg = msg.decompress().map_err(failed)?;
    }
    let data = msg.as_data_vec().map_err(|e| fail(&format!("OpenPGP: {e}"), "PGP_DECRYPT"))?;
    let verifying = parse_many(public_keys);
    let mut results = Vec::new();
    if let Message::Signed { reader, .. } = &msg {
        let n = reader.num_signatures().unwrap_or(0);
        for i in 0..n {
            let Ok(Some(sig)) = reader.signature(i) else { continue };
            let sig = sig.clone();
            let verify = |k: &SignedPublicKey| {
                msg.verify_nested_explicit(i, &k.primary_key).is_ok() || k.public_subkeys.iter().any(|s| msg.verify_nested_explicit(i, &s.key).is_ok())
            };
            results.push(check_signature(&sig, &verify, &verifying));
        }
    }
    Ok((data, results))
}

/// Check a detached signature (PGP/MIME) over canonical bytes.
pub fn verify_detached(bytes: &[u8], armored_signature: &str, public_keys: &[String]) -> ApiResult<Vec<SigResult>> {
    let (sig, _) = DetachedSignature::from_armor_single(armored_signature.as_bytes()).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    let keys = parse_many(public_keys);
    let verify = |k: &SignedPublicKey| verify_with(&sig.signature, k, bytes);
    Ok(vec![check_signature(&sig.signature, &verify, &keys)])
}

/// Key ids a detached signature was made with.
pub fn signature_key_ids(armored_signature: &str) -> Vec<String> {
    DetachedSignature::from_armor_single(armored_signature.as_bytes()).map(|(s, _)| issuer_ids(&s.signature)).unwrap_or_default()
}

/// Inline PGP in a text body: decrypt "BEGIN PGP MESSAGE" blocks and check
/// "BEGIN PGP SIGNED MESSAGE" texts. None: no inline PGP.
pub fn inline(text: &str, secret_keys: &[String], public_keys: &[String]) -> ApiResult<Option<(String, bool, Vec<SigResult>)>> {
    let enc = regex::Regex::new(r"(?s)-----BEGIN PGP MESSAGE-----.*?-----END PGP MESSAGE-----").expect("regex");
    if let Some(m) = enc.find(text) {
        let (data, mut sigs) = decrypt(m.as_str().as_bytes(), secret_keys, public_keys)?;
        let mut inner = String::from_utf8_lossy(&data).into_owned();
        // Some programs sign the text first and encrypt the signed text.
        if inner.contains("-----BEGIN PGP SIGNED MESSAGE-----")
            && let Some((t, _, s)) = inline(&inner, secret_keys, public_keys)?
        {
            inner = t;
            sigs = s;
        }
        return Ok(Some((format!("{}{}{}", &text[..m.start()], inner, &text[m.end()..]), true, sigs)));
    }
    let signed = regex::Regex::new(r"(?s)-----BEGIN PGP SIGNED MESSAGE-----.*?-----END PGP SIGNATURE-----").expect("regex");
    let Some(m) = signed.find(text) else { return Ok(None) };
    let (msg, _) = CleartextSignedMessage::from_armor(m.as_str().as_bytes()).map_err(|e| fail(&e.to_string(), "PGP_ERROR"))?;
    let keys = parse_many(public_keys);
    let sigs = msg
        .signatures()
        .iter()
        .map(|sig| {
            let text = msg.signed_text();
            let verify = |k: &SignedPublicKey| verify_with(sig, k, text.as_bytes());
            check_signature(sig, &verify, &keys)
        })
        .collect();
    Ok(Some((format!("{}{}{}", &text[..m.start()], msg.signed_text(), &text[m.end()..]), false, sigs)))
}

/* ------------------------------------------------------------------ */
/* Autocrypt                                                           */
/* ------------------------------------------------------------------ */

/// Largest key sent in an Autocrypt header (larger keys are left out).
const MAX_AUTOCRYPT_KEY: usize = 16 * 1024;

/// Public key reduced to the primary key, the user ID of the address and
/// the encryption subkey (the "minimal" key Autocrypt asks for).
pub fn minimal_key(key: &SignedPublicKey, email: &str) -> SignedPublicKey {
    let mut k = key.clone();
    let user = k.details.users.iter().position(|u| String::from_utf8_lossy(u.id.id()).to_lowercase().contains(&email.to_lowercase())).unwrap_or(0);
    if !k.details.users.is_empty() {
        k.details.users = vec![k.details.users[user].clone()];
    }
    k.details.user_attributes.clear();
    let enc = encryption_subkey(key).map(|s| s.key.legacy_key_id());
    k.public_subkeys.retain(|s| Some(s.key.legacy_key_id()) == enc);
    k
}

/// The value of the Autocrypt header for the own address ("" when not possible).
pub fn autocrypt_header(addr: &str, public_armored: &str, prefer_encrypt: bool) -> String {
    use base64::Engine;
    let Ok(key) = read_public(public_armored) else { return String::new() };
    let email = addr.to_lowercase();
    let minimal = minimal_key(&key, &email);
    let Ok(bytes) = minimal.to_bytes() else { return String::new() };
    if bytes.len() > MAX_AUTOCRYPT_KEY {
        return String::new();
    }
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    let lines: Vec<&str> = data.as_bytes().chunks(72).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    // Folded for the header: each line starts with a space.
    format!("addr={email}; {}keydata=\r\n {}", if prefer_encrypt { "prefer-encrypt=mutual; " } else { "" }, lines.join("\r\n "))
}

/// A parsed Autocrypt header: (addr, prefer-encrypt, key bytes).
pub fn parse_autocrypt(value: &str) -> Option<(String, String, Vec<u8>)> {
    use base64::Engine;
    let unfolded = value.replace("\r\n", "\n").replace("\n ", " ").replace("\n\t", " ");
    let mut attrs: HashMap<String, String> = HashMap::new();
    for part in unfolded.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            attrs.insert(k.trim().to_lowercase(), v.trim().to_string());
        }
    }
    // Unknown critical attributes (not starting with "_") make the header invalid.
    if attrs.keys().any(|k| !["addr", "prefer-encrypt", "keydata", "type"].contains(&k.as_str()) && !k.starts_with('_')) {
        return None;
    }
    if attrs.get("type").is_some_and(|t| t != "1") {
        return None;
    }
    let addr = attrs.get("addr")?.to_lowercase();
    let data: String = attrs.get("keydata")?.chars().filter(|c| !c.is_whitespace()).collect();
    let keydata = base64::engine::general_purpose::STANDARD.decode(data).ok().filter(|k| !k.is_empty())?;
    let prefer = if attrs.get("prefer-encrypt").is_some_and(|p| p == "mutual") { "mutual" } else { "nopreference" };
    Some((addr, prefer.into(), keydata))
}

/* ------------------------------------------------------------------ */
/* Finding keys of others: WKD and keys.openpgp.org                    */
/* ------------------------------------------------------------------ */

/// z-base-32 (used for the WKD file names).
pub fn zbase32(buf: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ybndrfg8ejkmcpqxot1uwisza345h769";
    let (mut bits, mut value, mut out) = (0u32, 0u32, String::new());
    for &byte in buf {
        value = (value << 8) | byte as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((value >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((value << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// The two WKD addresses of an e-mail address (advanced, then direct method).
pub fn wkd_urls(email: &str) -> Vec<String> {
    use sha1::Digest;
    let Some((local, domain)) = email.split_once('@') else { return Vec::new() };
    if local.is_empty() || domain.is_empty() {
        return Vec::new();
    }
    let d = domain.to_lowercase();
    let hash = zbase32(&sha1::Sha1::digest(local.to_lowercase().as_bytes()));
    let l = crate::mail::http::enc(local);
    vec![format!("https://openpgpkey.{d}/.well-known/openpgpkey/{d}/hu/{hash}?l={l}"), format!("https://{d}/.well-known/openpgpkey/hu/{hash}?l={l}")]
}

type Lookup = Option<(String, Value, &'static str)>;
static LOOKUPS: Mutex<Option<HashMap<String, (std::time::Instant, Lookup)>>> = Mutex::new(None);

/// Fetch with a time limit; only https and only small answers.
async fn fetch_key(url: &str, accept: &str) -> Option<Vec<u8>> {
    let res = crate::net::client().get(url).header("Accept", accept).timeout(Duration::from_secs(6)).send().await.ok()?;
    if !res.status().is_success() || res.url().scheme() != "https" {
        return None;
    }
    let buf = res.bytes().await.ok()?;
    (!buf.is_empty() && buf.len() < 512 * 1024).then(|| buf.to_vec())
}

/// Look up the key of an address: WKD at the address's own domain, and
/// keys.openpgp.org when `keyserver` is on (the server learns the address).
/// Only a usable key whose user ID has exactly this address is taken.
/// Returns (armored public key, description, source).
pub async fn lookup(email: &str, wkd: bool, keyserver: bool) -> Lookup {
    let e = email.trim().to_lowercase();
    let valid = e.split_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')) && !e.contains(char::is_whitespace);
    if !valid || (!wkd && !keyserver) {
        return None;
    }
    let cache_key = format!("{e}|{wkd}|{keyserver}");
    if let Some((at, r)) = LOOKUPS.lock().as_ref().and_then(|m| m.get(&cache_key)).cloned()
        && at.elapsed() < Duration::from_secs(6 * 3600)
    {
        return r;
    }
    let mut tries: Vec<(String, &'static str, &'static str)> = Vec::new();
    if wkd {
        tries.extend(wkd_urls(&e).into_iter().map(|u| (u, "wkd", "application/octet-stream")));
    }
    if keyserver {
        tries.push((format!("https://keys.openpgp.org/vks/v1/by-email/{}", crate::mail::http::enc(&e)), "keyserver", "application/pgp-keys"));
    }
    let mut result = None;
    for (url, source, accept) in tries {
        let Some(buf) = fetch_key(&url, accept).await else { continue };
        for key in read_keys(&buf).unwrap_or_default() {
            let public = key.public();
            let info = describe(&public, false);
            let usable = info["emails"].as_array().is_some_and(|l| l.iter().any(|x| x == e.as_str()))
                && info["revoked"] != true
                && info["expired"] != true
                && info["canEncrypt"] == true;
            if usable && let Ok(armored) = armor_public(&public) {
                result = Some((armored, info, source));
                break;
            }
        }
        if result.is_some() {
            break;
        }
    }
    LOOKUPS.lock().get_or_insert_with(HashMap::new).insert(cache_key, (std::time::Instant::now(), result.clone()));
    result
}

/// Fingerprint in groups of four for display ("ABCD 1234 …").
pub fn format_fingerprint(fp: &str) -> String {
    fp.to_uppercase().as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_sign_encrypt() {
        let (public, secret, info) = generate("Anna", &["anna@example.org".into()]).unwrap();
        assert_eq!(info["emails"][0], "anna@example.org");
        assert_eq!(info["canEncrypt"], true);
        // Detached signature.
        let (sig, micalg) = sign_detached(b"Hello\r\n", &secret).unwrap();
        assert_eq!(micalg, "pgp-sha256");
        let r = verify_detached(b"Hello\r\n", &sig, std::slice::from_ref(&public)).unwrap();
        assert_eq!(r[0].valid, Some(true));
        let r = verify_detached(b"Hallo\r\n", &sig, std::slice::from_ref(&public)).unwrap();
        assert_eq!(r[0].valid, Some(false));
        let r = verify_detached(b"Hello\r\n", &sig, &[]).unwrap();
        assert_eq!(r[0].valid, None);
        // Encrypted and signed.
        let msg = encrypt(b"secret text", std::slice::from_ref(&public), &secret).unwrap();
        let (data, sigs) = decrypt(msg.as_bytes(), std::slice::from_ref(&secret), std::slice::from_ref(&public)).unwrap();
        assert_eq!(data, b"secret text");
        assert_eq!(sigs.len(), 1);
        assert_eq!(sigs[0].valid, Some(true));
        // Inline.
        let (text, encrypted, _) = inline(&format!("Hi\n{msg}\nBye"), std::slice::from_ref(&secret), &[]).unwrap().unwrap();
        assert!(encrypted && text.contains("secret text"));
        // Backup with passphrase and import again.
        let protected = backup(&secret, "correct horse battery").unwrap();
        let key = read_secret(&protected).unwrap();
        assert!(unlock_secret(key.clone(), "wrong passphrase").is_err());
        let (_, open, _) = unlock_secret(key, "correct horse battery").unwrap();
        let (data, _) = decrypt(msg.as_bytes(), &[open], &[]).unwrap();
        assert_eq!(data, b"secret text");
        // Autocrypt.
        let header = autocrypt_header("anna@example.org", &public, true);
        let (addr, prefer, keydata) = parse_autocrypt(&header).unwrap();
        assert_eq!((addr.as_str(), prefer.as_str()), ("anna@example.org", "mutual"));
        let keys = read_keys(&keydata).unwrap();
        assert_eq!(describe(&keys[0].public(), false)["fingerprint"], info["fingerprint"]);
    }

    #[test]
    fn wkd() {
        assert_eq!(zbase32(&[0xf0, 0xbf, 0xc7]), "6n9hq");
        let urls = wkd_urls("Joe.Doe@Example.ORG");
        assert_eq!(urls[1], "https://example.org/.well-known/openpgpkey/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe");
    }
}
