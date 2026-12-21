//! Protection of stored passwords and tokens.
//!
//! Account passwords, OAuth refresh tokens, keys of file-sharing services and
//! the like are kept in the data file, but never in clear text:
//!
//! * **Installed program** - a random 256-bit master key lives in the
//!   operating system's credential store (Windows Credential Manager, macOS
//!   keychain, Secret Service / KWallet on Linux). Secrets are sealed with
//!   AES-256-GCM under that key and stored as `enc:<base64>`.
//! * **Mobile** (iOS, Android) - the master key is kept in a file inside the
//!   app's private container, which other apps cannot read.
//! * **Portable mode** - the key is derived from the master password the
//!   user chose (scrypt, see portable.rs) and secrets are stored as
//!   `pw1:<base64>`. Without a master password they are only encoded
//!   (`b64:`), which the start window clearly says.
//!
//! When no credential store is reachable (a Linux desktop without Secret
//! Service), secrets fall back to `b64:`; `available()` reports this so the
//! interface can warn.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::RwLock;
use rand::RngExt;
use std::path::PathBuf;

/// Name under which the master key is filed in the credential store.
const SERVICE: &str = "AUTEVICO Bureau Mails";
const ACCOUNT: &str = "master-key";

/// Prefix of values sealed with the key of the credential store.
pub const PREFIX_INSTALLED: &str = "enc:";
/// Prefix of values sealed with the portable master password.
pub const PREFIX_PORTABLE: &str = "pw1:";
/// Prefix of values that are only encoded (no key available).
pub const PREFIX_PLAIN: &str = "b64:";

/// Seal `plain` with AES-256-GCM: base64(nonce ‖ ciphertext ‖ tag).
pub fn seal(plain: &str, key: &[u8; 32]) -> String {
    let cipher = Aes256Gcm::new(key.into());
    let mut nonce = [0u8; 12];
    rand::rng().fill(&mut nonce);
    let data = cipher
        .encrypt(&Nonce::from(nonce), plain.as_bytes())
        .expect("AES-GCM encryption cannot fail for in-memory data");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&data);
    B64.encode(out)
}

/// Open a value made by [`seal`]; None when the key is wrong or it was altered.
pub fn unseal(b64: &str, key: &[u8; 32]) -> Option<String> {
    let raw = B64.decode(b64.trim()).ok()?;
    if raw.len() < 12 + 16 {
        return None;
    }
    let cipher = Aes256Gcm::new(key.into());
    let nonce: [u8; 12] = raw[..12].try_into().ok()?;
    let plain = cipher.decrypt(&Nonce::from(nonce), &raw[12..]).ok()?;
    String::from_utf8(plain).ok()
}

/// Where the master key of an installed program comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Operating system credential store (or key file on mobile).
    Installed,
    /// Portable mode: key from the master password (may be none).
    Portable,
}

/// The process-wide secret box.
pub struct Secrets {
    mode: RwLock<Mode>,
    key: RwLock<Option<[u8; 32]>>,
    /// Folder for the key file on mobile platforms.
    key_dir: RwLock<Option<PathBuf>>,
}

impl Default for Secrets {
    fn default() -> Self {
        Self::new()
    }
}

impl Secrets {
    pub fn new() -> Self {
        Self { mode: RwLock::new(Mode::Installed), key: RwLock::new(None), key_dir: RwLock::new(None) }
    }

    /// Installed program: load (or create) the master key.
    pub fn init_installed(&self, data_dir: PathBuf) {
        *self.mode.write() = Mode::Installed;
        *self.key_dir.write() = Some(data_dir);
        *self.key.write() = load_or_create_master_key(self.key_dir.read().as_ref());
    }

    /// Portable mode: the key is set by portable.rs once the user unlocked.
    pub fn init_portable(&self) {
        *self.mode.write() = Mode::Portable;
        *self.key.write() = None;
    }

    /// Portable mode: use this key from now on (None = no master password).
    pub fn set_portable_key(&self, key: Option<[u8; 32]>) {
        *self.key.write() = key;
    }

    pub fn mode(&self) -> Mode {
        *self.mode.read()
    }

    /// Are secrets really encrypted (and not only encoded)?
    pub fn available(&self) -> bool {
        self.key.read().is_some()
    }

    /// Protect a secret for storage ("" stays "").
    pub fn encrypt(&self, plain: &str) -> String {
        if plain.is_empty() {
            return String::new();
        }
        match (*self.key.read(), self.mode()) {
            (Some(k), Mode::Installed) => format!("{PREFIX_INSTALLED}{}", seal(plain, &k)),
            (Some(k), Mode::Portable) => format!("{PREFIX_PORTABLE}{}", seal(plain, &k)),
            (None, _) => format!("{PREFIX_PLAIN}{}", B64.encode(plain.as_bytes())),
        }
    }

    /// Read a stored secret; "" when it cannot be opened (other computer,
    /// other master password) - the user is then asked to sign in again.
    pub fn decrypt(&self, stored: &str) -> String {
        if stored.len() < 4 {
            return String::new();
        }
        let (kind, data) = stored.split_at(4);
        match kind {
            PREFIX_PLAIN => B64.decode(data).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_default(),
            PREFIX_INSTALLED | PREFIX_PORTABLE => match *self.key.read() {
                Some(k) => unseal(data, &k).unwrap_or_default(),
                None => String::new(),
            },
            _ => String::new(),
        }
    }
}

/// Fetch the master key from the credential store, creating it on first start.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn load_or_create_master_key(_dir: Option<&PathBuf>) -> Option<[u8; 32]> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT).ok()?;
    if let Ok(raw) = entry.get_secret() {
        if let Ok(k) = <[u8; 32]>::try_from(raw.as_slice()) {
            return Some(k);
        }
    }
    let mut k = [0u8; 32];
    rand::rng().fill(&mut k);
    entry.set_secret(&k).ok()?;
    // Read it back: a store that silently drops values must not be trusted,
    // or every secret written now would be unreadable after a restart.
    let back = entry.get_secret().ok()?;
    (back.as_slice() == k).then_some(k)
}

/// Mobile: the key file lives in the app's private container.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn load_or_create_master_key(dir: Option<&PathBuf>) -> Option<[u8; 32]> {
    let _ = (SERVICE, ACCOUNT);
    let file = dir?.join("master.key");
    if let Ok(raw) = std::fs::read(&file) {
        if let Ok(k) = <[u8; 32]>::try_from(raw.as_slice()) {
            return Some(k);
        }
    }
    let mut k = [0u8; 32];
    rand::rng().fill(&mut k);
    std::fs::create_dir_all(dir?).ok()?;
    std::fs::write(&file, k).ok()?;
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip() {
        let k = [7u8; 32];
        let v = seal("geheim äöü", &k);
        assert_eq!(unseal(&v, &k).as_deref(), Some("geheim äöü"));
        assert_eq!(unseal(&v, &[8u8; 32]), None);
    }

    #[test]
    fn plain_and_portable() {
        let s = Secrets::new();
        s.init_portable();
        let enc = s.encrypt("pw");
        assert!(enc.starts_with(PREFIX_PLAIN));
        assert_eq!(s.decrypt(&enc), "pw");
        s.set_portable_key(Some([1u8; 32]));
        let enc = s.encrypt("pw");
        assert!(enc.starts_with(PREFIX_PORTABLE));
        assert_eq!(s.decrypt(&enc), "pw");
        s.set_portable_key(Some([2u8; 32]));
        assert_eq!(s.decrypt(&enc), "");
        assert_eq!(s.encrypt(""), "");
    }
}
