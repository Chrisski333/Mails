//! Interface of the message encryption (OpenPGP and S/MIME) towards the
//! mail service; the work is done in `crate::crypto`.

pub use crate::crypto::{autocrypt_for, learn_autocrypt, looks_protected, protect, unwrap, unwrap_inline};
use serde_json::Value;
use tauri::AppHandle;

/// Public keys attached to a message (offered for import), with "known"
/// set when the key store already has them.
pub fn keys_in_attachments(app: &AppHandle, list: &[super::mime::Attachment]) -> Value {
    let mut keys = crate::crypto::keys_in_attachments(list);
    crate::crypto::mark_known_keys(app, &mut keys);
    keys
}
