//! Interface of the message encryption (OpenPGP and S/MIME) towards the
//! mail service. Encrypted and signed messages are recognised; the
//! cryptographic operations themselves are provided by this module.

use super::mime::Attachment;
use crate::error::{ApiError, ApiResult};
use serde_json::{Value, json};
use tauri::AppHandle;

/// Is the message encrypted or signed (S/MIME or PGP/MIME)?
pub fn looks_protected(raw: &[u8]) -> bool {
    let head = String::from_utf8_lossy(super::mime::header_block(raw)).to_lowercase();
    ["application/pkcs7-mime", "application/x-pkcs7-mime", "multipart/signed", "multipart/encrypted"].iter().any(|t| head.contains(t))
}

/// Decrypt / verify a message: (inner source, security state).
pub async fn unwrap(_app: &AppHandle, raw: &[u8], _from: &str, _date: &str) -> (Vec<u8>, Value) {
    if !looks_protected(raw) {
        return (raw.to_vec(), Value::Null);
    }
    let head = String::from_utf8_lossy(super::mime::header_block(raw)).to_lowercase();
    if head.contains("multipart/signed") {
        // The signed content is shown; the signature counts as not checked.
        return (raw.to_vec(), json!({ "encrypted": null, "signature": { "status": "unchecked" } }));
    }
    (raw.to_vec(), json!({ "encrypted": null, "signature": null, "error": "decryptFailed", "errorDetail": "unsupported" }))
}

/// Inline PGP ("-----BEGIN PGP MESSAGE-----" in the text).
pub async fn unwrap_inline(_app: &AppHandle, _text: &str, _from: &str) -> Option<(String, Value)> {
    None
}

/// Sign and/or encrypt an outgoing message.
pub async fn protect(_app: &AppHandle, _account: &str, _raw: &[u8], _security: &Value, _recipients: &[String], _draft: bool) -> ApiResult<Vec<u8>> {
    Err(ApiError::new("Signing and encryption are not available.", "CRYPTO_UNAVAILABLE"))
}

/// The Autocrypt header for a sender address ("" when none).
pub async fn autocrypt_for(_app: &AppHandle, _account: &str, _address: &str) -> String {
    String::new()
}

/// Learn the key of an Autocrypt header.
pub async fn learn_autocrypt(_app: &AppHandle, _header: &str, _from: &str, _date: &str) {}

/// Keys attached to a message (offered for import).
pub fn keys_in_attachments(_list: &[Attachment]) -> Value {
    json!([])
}
