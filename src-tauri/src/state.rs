//! State shared by every part of the core.
//!
//! One `App` value lives in Tauri's state manager for the whole run. The
//! store (settings, accounts) is created only once the data folder is known
//! and - in portable mode - unlocked; until then `store()` reports
//! PORTABLE_LOCKED, which the interface never sees because the main window
//! opens only after unlocking.

use crate::error::{ApiError, ApiResult};
use crate::portable::Portable;
use crate::secrets::Secrets;
use crate::store::Store;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

/// Notes closed "until restart" are remembered at most this many.
const HIDDEN_NOTES_MAX: usize = 20_000;

pub struct App {
    /// Folder with settings, cache, keys and contacts.
    pub data_dir: PathBuf,
    /// Folder for short-lived files (dropped files, previews, prints).
    pub temp_dir: PathBuf,
    /// Where the installed program keeps its data (for the portable take-over).
    pub default_data_dir: PathBuf,
    pub secrets: Arc<Secrets>,
    pub portable: Option<Portable>,
    store: OnceLock<Arc<Store>>,
    /// mailto: link that arrived before a main window was ready.
    pub pending_mailto: Mutex<Option<Value>>,
    /// Notes the user closed until the program restarts (notices.js).
    pub hidden_notes: Mutex<HashSet<String>>,
    last_main: Mutex<String>,
    /// Files the user chose or dropped in this run: only these may be read
    /// by path (attachments, imports, uploads).
    allowed_paths: Mutex<HashSet<PathBuf>>,
    /// Version of the program (from tauri.conf.json).
    pub version: String,
}

impl App {
    pub fn new(data_dir: PathBuf, default_data_dir: PathBuf, portable: bool, version: String) -> Self {
        let secrets = Arc::new(Secrets::new());
        let portable = portable.then(|| Portable::new(data_dir.clone(), Arc::clone(&secrets)));
        if portable.is_none() {
            secrets.init_installed(data_dir.clone());
        }
        let temp_dir = std::env::temp_dir().join(format!("mails-{}", uuid::Uuid::new_v4()));
        Self {
            data_dir,
            temp_dir,
            default_data_dir,
            secrets,
            portable,
            store: OnceLock::new(),
            pending_mailto: Mutex::new(None),
            hidden_notes: Mutex::new(HashSet::new()),
            last_main: Mutex::new("main".into()),
            allowed_paths: Mutex::new(HashSet::new()),
            version,
        }
    }

    /// Settings and accounts; available once the portable mode is unlocked.
    pub fn store(&self) -> ApiResult<Arc<Store>> {
        if self.portable.as_ref().is_some_and(|p| !p.unlocked()) {
            return Err(ApiError::new("Portable mode is locked", "PORTABLE_LOCKED"));
        }
        Ok(Arc::clone(self.store.get_or_init(|| Arc::new(Store::new(&self.data_dir, Arc::clone(&self.secrets))))))
    }

    pub fn set_last_main(&self, label: &str) {
        *self.last_main.lock() = label.to_string();
    }

    pub fn last_main(&self) -> String {
        self.last_main.lock().clone()
    }

    /// A fresh private folder inside the temporary directory.
    pub fn fresh_temp_dir(&self) -> std::io::Result<PathBuf> {
        let dir = self.temp_dir.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.temp_dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(dir)
    }

    /// Remember a file the user chose (dialog, drop) for later requests.
    pub fn allow_path(&self, path: &std::path::Path) {
        let mut set = self.allowed_paths.lock();
        if set.len() < 100_000 {
            set.insert(path.to_path_buf());
        }
    }

    /// May the interface read this file? (Chosen or dropped by the user,
    /// or created by the core in its temporary folder.)
    pub fn path_allowed(&self, path: &std::path::Path) -> bool {
        path.starts_with(&self.temp_dir) || self.allowed_paths.lock().contains(path)
    }

    pub fn hide_note(&self, key: &str) {
        let mut set = self.hidden_notes.lock();
        if set.len() < HIDDEN_NOTES_MAX {
            set.insert(key.to_string());
        }
    }

    /// The language the core speaks (menus, dialogs).
    pub fn language(&self) -> String {
        let setting = self
            .store()
            .ok()
            .and_then(|s| s.settings()["language"].as_str().map(String::from))
            .unwrap_or_else(|| "auto".into());
        crate::i18n::resolve(&setting, &crate::i18n::system_locale())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.temp_dir);
    }
}
