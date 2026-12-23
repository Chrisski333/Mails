//! Push notification of new mail: one task per account.
//!
//! * IMAP: IDLE on a connection of its own (imap::watch_inbox); after a
//!   broken connection the next try waits 30 s, doubling up to 10 min.
//! * Graph, Gmail, JMAP: a cheap check for changes every 30 s.
//! * POP3: none (the server cannot tell; the window checks regularly).
//!
//! New mail is told to the main windows as "mail:changed" for the inbox.

use super::backend::{Backend, Kind};
use parking_lot::Mutex;
use serde_json::json;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;
use tauri::AppHandle;

const API_INTERVAL: Duration = Duration::from_secs(30);
const FIRST_DELAY: Duration = Duration::from_secs(30);
const MAX_DELAY: Duration = Duration::from_secs(10 * 60);

/// Running watchers: account → (kind, task).
static WATCHED: LazyLock<Mutex<HashMap<String, (Kind, tauri::async_runtime::JoinHandle<()>)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn notify(app: &AppHandle, id: &str) {
    crate::windows::to_mains(app, "mail:changed", json!({ "accountId": id, "folder": "INBOX" }));
}

async fn run(app: AppHandle, id: String, kind: Kind) {
    let mut delay = FIRST_DELAY;
    let mut cursor: Option<String> = None;
    loop {
        // The account is read again each round (tokens, changed settings).
        let Ok(account) = super::service::open(&app, &id) else { return };
        if kind == Kind::Imap {
            let (a, i) = (app.clone(), id.clone());
            let result = super::imap::watch_inbox(&app, &account, &move || notify(&a, &i)).await;
            if result.is_ok() {
                delay = FIRST_DELAY;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_DELAY);
            continue;
        }
        match Backend::new(&app, &account).changes(cursor.as_deref()).await {
            Ok(Some((next, changed))) => {
                cursor = Some(next);
                delay = API_INTERVAL;
                if changed {
                    notify(&app, &id);
                }
                tokio::time::sleep(API_INTERVAL).await;
            }
            Ok(None) => return,
            Err(_) => {
                delay = (delay * 2).min(MAX_DELAY);
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Start and stop watchers to match the accounts and the "push" setting.
pub fn sync(app: &AppHandle) {
    let Ok(store) = super::service::store(app) else { return };
    let enabled = store.settings()["push"] != json!(false);
    let mut wanted: HashMap<String, Kind> = HashMap::new();
    if enabled {
        for a in store.list_accounts().as_array().into_iter().flatten() {
            let kind = Kind::of(a);
            if kind != Kind::Pop3 {
                if let Some(id) = a["id"].as_str() {
                    wanted.insert(id.to_string(), kind);
                }
            }
        }
    }
    let mut watched = WATCHED.lock();
    watched.retain(|id, (kind, task)| {
        let keep = wanted.get(id) == Some(kind);
        if !keep {
            task.abort();
        }
        keep
    });
    for (id, kind) in wanted {
        if watched.contains_key(&id) {
            continue;
        }
        let task = tauri::async_runtime::spawn(run(app.clone(), id.clone(), kind));
        watched.insert(id, (kind, task));
    }
}

/// Start the watcher of an account anew (changed settings).
pub fn restart(app: &AppHandle, id: &str) {
    if let Some((_, task)) = WATCHED.lock().remove(id) {
        task.abort();
    }
    sync(app);
}

pub fn stop_all() {
    for (_, (_, task)) in WATCHED.lock().drain() {
        task.abort();
    }
}
