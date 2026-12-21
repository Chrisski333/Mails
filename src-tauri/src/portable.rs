//! Portable mode (Windows, Linux, macOS).
//!
//! When a folder named `Mails-data` lies next to the program (next to the
//! .exe, the AppImage or the .app bundle), the program keeps ALL its data
//! there instead of in the user profile - settings, accounts, cache, keys.
//! The program can then run from a USB stick and leaves nothing behind on
//! the computer.
//!
//! The operating system's credential store cannot travel with the stick, so
//! secrets are sealed with a key derived from a **master password** instead
//! (scrypt N=2^15, r=8, p=1 → AES-256-GCM, prefix `pw1:`). The start window
//! (ui/portable.html) asks for it before the main window opens. Without a
//! master password secrets are only encoded - the window says so.
//!
//! `portable.json` in the data folder records whether a password is set,
//! its salt and a check value that tells a wrong password from a right one.

use crate::error::{ApiError, ApiResult};
use crate::secrets::{self, PREFIX_INSTALLED, PREFIX_PLAIN, PREFIX_PORTABLE, Secrets};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::Mutex;
use rand::RngExt;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Name of the data folder next to the program.
pub const DATA_DIR: &str = "Mails-data";
const CONFIG: &str = "portable.json";
/// Text sealed with the key: opening it proves the password right.
const CHECK: &str = "AUTEVICO Bureau Mails portable";
/// Files of the data folder that contain sealed secrets.
pub const SECRET_FILES: [&str; 2] = ["mails.json", "keys.json"];
/// Folders and files never copied when the installed data is taken over.
const SKIP: [&str; 8] = ["EBWebView", "WebKit", "cache", "logs", "tmp", "lock", "master.key", CONFIG];

/// Folder the program was started from (the .app's parent on macOS, the
/// AppImage's folder on Linux).
pub fn program_dir() -> Option<PathBuf> {
    if let Some(img) = std::env::var_os("APPIMAGE") {
        return Path::new(&img).parent().map(Path::to_path_buf);
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    // …/Name.app/Contents/MacOS/mails → …/
    if cfg!(target_os = "macos") {
        let mut it = exe.ancestors();
        let (_, macos, contents, app) = (it.next(), it.next(), it.next(), it.next());
        if let (Some(m), Some(c), Some(a)) = (macos, contents, app) {
            if m.ends_with("MacOS") && c.ends_with("Contents") && a.extension().is_some_and(|e| e == "app") {
                return a.parent().map(Path::to_path_buf);
            }
        }
    }
    exe.parent().map(Path::to_path_buf)
}

/// The portable data folder if it exists. In development the variable
/// MAILS_PORTABLE_DEV names the folder that should hold `Mails-data`.
pub fn find_data_dir() -> Option<PathBuf> {
    let base = if cfg!(debug_assertions) {
        std::env::var_os("MAILS_PORTABLE_DEV").map(PathBuf::from)?
    } else if cfg!(any(target_os = "android", target_os = "ios")) {
        return None;
    } else {
        program_dir()?
    };
    let dir = base.join(DATA_DIR);
    dir.is_dir().then(|| dir.canonicalize().unwrap_or(dir))
}

/// What the start window has to ask.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Needs {
    /// Nothing (unlocked, or no master password).
    None,
    /// First start: choose a master password (or none).
    Create,
    /// Enter the master password.
    Unlock,
}

impl Needs {
    pub fn as_str(self) -> &'static str {
        match self {
            Needs::None => "none",
            Needs::Create => "create",
            Needs::Unlock => "unlock",
        }
    }
}

/// State of the portable mode.
pub struct Portable {
    dir: PathBuf,
    secrets: Arc<Secrets>,
    open: Mutex<bool>,
}

fn derive(password: &str, salt: &[u8]) -> ApiResult<[u8; 32]> {
    let params = scrypt::Params::new(15, 8, 1).map_err(|e| ApiError::msg(e.to_string()))?;
    let mut key = [0u8; 32];
    // NFC normalisation: the same password typed on macOS and Windows.
    let pw: String = unicode_nfc(password);
    scrypt::scrypt(pw.as_bytes(), salt, &params, &mut key).map_err(|e| ApiError::msg(e.to_string()))?;
    Ok(key)
}

/// Composed form of a password; precomposed input (the usual case on every
/// keyboard) passes unchanged.
fn unicode_nfc(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect()
}

impl Portable {
    pub fn new(dir: PathBuf, secrets: Arc<Secrets>) -> Self {
        secrets.init_portable();
        Self { dir, secrets, open: Mutex::new(false) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn config(&self) -> Option<Value> {
        std::fs::read(self.dir.join(CONFIG)).ok().and_then(|b| serde_json::from_slice(&b).ok())
    }

    fn write_config(&self, c: &Value) -> ApiResult<()> {
        crate::store::write_atomic(&self.dir.join(CONFIG), &serde_json::to_vec_pretty(c)?)?;
        Ok(())
    }

    pub fn needs(&self) -> Needs {
        if *self.open.lock() {
            return Needs::None;
        }
        match self.config() {
            None => Needs::Create,
            Some(c) if c["password"] == true => Needs::Unlock,
            Some(_) => Needs::None,
        }
    }

    pub fn unlocked(&self) -> bool {
        *self.open.lock()
    }

    pub fn has_password(&self) -> bool {
        self.secrets.available()
    }

    fn new_config(password: &str) -> ApiResult<(Value, Option<[u8; 32]>)> {
        if password.is_empty() {
            return Ok((json!({ "version": 1, "password": false }), None));
        }
        let mut salt = [0u8; 16];
        rand::rng().fill(&mut salt);
        let key = derive(password, &salt)?;
        Ok((json!({ "version": 1, "password": true, "salt": B64.encode(salt), "check": secrets::seal(CHECK, &key) }), Some(key)))
    }

    /// First start: set the master password ("" = none).
    pub fn create(&self, password: &str) -> ApiResult<()> {
        let (cfg, key) = Self::new_config(password)?;
        self.write_config(&cfg)?;
        self.secrets.set_portable_key(key);
        *self.open.lock() = true;
        Ok(())
    }

    /// Check the master password; false when it is wrong.
    pub fn unlock(&self, password: &str) -> ApiResult<bool> {
        let Some(c) = self.config() else {
            *self.open.lock() = true;
            return Ok(true);
        };
        if c["password"] != true {
            *self.open.lock() = true;
            return Ok(true);
        }
        let salt = B64.decode(c["salt"].as_str().unwrap_or_default()).map_err(|_| ApiError::msg("Damaged portable.json"))?;
        let key = derive(password, &salt)?;
        if secrets::unseal(c["check"].as_str().unwrap_or_default(), &key).as_deref() != Some(CHECK) {
            return Ok(false);
        }
        self.secrets.set_portable_key(Some(key));
        *self.open.lock() = true;
        Ok(true)
    }

    /// Re-seal every secret in the data files: `dec` opens the old value,
    /// `enc` seals the clear text again. Returns the number of secrets.
    fn reencrypt_files(&self, dec: &dyn Fn(&str) -> String, enc: &dyn Fn(&str) -> String) -> usize {
        let mut count = 0;
        for name in SECRET_FILES {
            let file = self.dir.join(name);
            let Some(json) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
            let (value, n) = reencrypt_value(&json, dec, enc);
            count += n;
            if let Ok(bytes) = serde_json::to_vec_pretty(&value) {
                let _ = crate::store::write_atomic(&file, &bytes);
            }
        }
        count
    }

    /// Change (or set, or remove) the master password while unlocked.
    pub fn change_password(&self, password: &str) -> ApiResult<usize> {
        if !self.unlocked() {
            return Err(ApiError::new("Portable mode is locked", "PORTABLE_LOCKED"));
        }
        let (cfg, key) = Self::new_config(password)?;
        let old = Arc::clone(&self.secrets);
        let dec = move |s: &str| old.decrypt(s);
        let enc = |plain: &str| match key {
            Some(k) => format!("{PREFIX_PORTABLE}{}", secrets::seal(plain, &k)),
            None => format!("{PREFIX_PLAIN}{}", B64.encode(plain.as_bytes())),
        };
        let count = self.reencrypt_files(&dec, &enc);
        self.write_config(&cfg)?;
        self.secrets.set_portable_key(key);
        Ok(count)
    }

    /// Password forgotten: every secret is removed (accounts stay, the user
    /// signs in again) and a new master password is set.
    pub fn forget(&self, password: &str) -> ApiResult<usize> {
        let count = self.reencrypt_files(&|_| String::new(), &|_| String::new());
        let _ = std::fs::remove_file(self.dir.join(CONFIG));
        *self.open.lock() = false;
        self.create(password)?;
        Ok(count)
    }

    /// The data of an installed copy of the program, when there is some and
    /// it is not this folder itself.
    pub fn installed_data(&self, default_dir: &Path) -> Option<PathBuf> {
        let same = default_dir.canonicalize().ok() == self.dir.canonicalize().ok();
        (!same && default_dir.join(crate::store::DATA_FILE).is_file()).then(|| default_dir.to_path_buf())
    }

    /// Take over the installed program's data: copy it, then seal its
    /// secrets (sealed with the credential store's key) with the master password.
    pub fn take_over(&self, from: &Path) -> ApiResult<usize> {
        copy_dir(from, &self.dir)?;
        let installed = Secrets::new();
        installed.init_installed(from.to_path_buf());
        let dec = |s: &str| if s.starts_with(PREFIX_INSTALLED) || s.starts_with(PREFIX_PLAIN) { installed.decrypt(s) } else { String::new() };
        let mine = Arc::clone(&self.secrets);
        let enc = move |plain: &str| mine.encrypt(plain);
        Ok(self.reencrypt_files(&dec, &enc))
    }
}

/// Walk a JSON value and re-seal every string that looks like a secret.
pub fn reencrypt_value(v: &Value, dec: &dyn Fn(&str) -> String, enc: &dyn Fn(&str) -> String) -> (Value, usize) {
    fn walk(v: &Value, dec: &dyn Fn(&str) -> String, enc: &dyn Fn(&str) -> String, n: &mut usize) -> Value {
        match v {
            Value::String(s) if [PREFIX_INSTALLED, PREFIX_PLAIN, PREFIX_PORTABLE].iter().any(|p| s.starts_with(p)) => {
                *n += 1;
                let plain = dec(s);
                Value::String(if plain.is_empty() { String::new() } else { enc(&plain) })
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| walk(x, dec, enc, n)).collect()),
            Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), walk(x, dec, enc, n))).collect()),
            other => other.clone(),
        }
    }
    let mut n = 0;
    let out = walk(v, dec, enc, &mut n);
    (out, n)
}

/// Copy a folder tree, leaving out caches and machine-bound files.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<usize> {
    let mut files = 0;
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        if SKIP.iter().any(|s| name.to_string_lossy().eq_ignore_ascii_case(s)) {
            continue;
        }
        let t = e.file_type()?;
        if t.is_dir() {
            files += copy_dir(&e.path(), &to.join(&name))?;
        } else if t.is_file() {
            std::fs::copy(e.path(), to.join(&name))?;
            files += 1;
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_unlock_change_forget() {
        let dir = std::env::temp_dir().join(format!("mails-portable-{}", crate::json::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let secrets = Arc::new(Secrets::new());
        let p = Portable::new(dir.clone(), Arc::clone(&secrets));
        assert_eq!(p.needs(), Needs::Create);
        p.create("Geheim1").unwrap();
        let sealed = secrets.encrypt("imap-pw");
        assert!(sealed.starts_with(PREFIX_PORTABLE));
        std::fs::write(dir.join("mails.json"), serde_json::to_vec(&json!({ "accounts": [{ "secret": sealed }] })).unwrap()).unwrap();

        // A new start: locked until the right password is given.
        let s2 = Arc::new(Secrets::new());
        let p2 = Portable::new(dir.clone(), Arc::clone(&s2));
        assert_eq!(p2.needs(), Needs::Unlock);
        assert!(!p2.unlock("falsch").unwrap());
        assert!(p2.unlock("Geheim1").unwrap());
        assert_eq!(p2.change_password("Neu2").unwrap(), 1);
        let raw: Value = serde_json::from_slice(&std::fs::read(dir.join("mails.json")).unwrap()).unwrap();
        assert_eq!(s2.decrypt(raw["accounts"][0]["secret"].as_str().unwrap()), "imap-pw");
        assert_eq!(p2.forget("").unwrap(), 1);
        let raw: Value = serde_json::from_slice(&std::fs::read(dir.join("mails.json")).unwrap()).unwrap();
        assert_eq!(raw["accounts"][0]["secret"], "");
        std::fs::remove_dir_all(dir).ok();
    }
}
