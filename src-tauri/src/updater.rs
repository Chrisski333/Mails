//! Looking for, downloading and installing new versions.
//!
//! Releases are published on GitHub. When the build carries the public key
//! of the release signing key (variable MAILS_UPDATER_PUBKEY at build time,
//! set by the release workflow), Tauri's updater downloads the new version,
//! checks its signature and installs it: Windows installer, macOS app,
//! Linux AppImage. Other kinds of installation (Debian/Fedora/Arch packages,
//! the portable program, builds without the key) only learn that a new
//! version exists; "Download" then opens the release page in the browser.
//! The app stores update iOS and Android themselves.
//!
//! Status events go to the windows as "update" (app.js onUpdate):
//! available / current / downloading / ready / error.

use crate::state::App;
use crate::windows;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Manager};

/// The repository the releases come from.
pub const REPO: &str = "Chrisski333/Mails";
/// Release page opened when the program cannot update itself.
pub const RELEASES_URL: &str = "https://github.com/Chrisski333/Mails/releases/latest";
/// Public key of the signing key (minisign), when this build has one.
const PUBKEY: Option<&str> = option_env!("MAILS_UPDATER_PUBKEY");

static CHECKING: AtomicBool = AtomicBool::new(false);

#[cfg(desktop)]
static PENDING: Mutex<Option<(tauri_plugin_updater::Update, Option<Vec<u8>>)>> = Mutex::new(None);
#[cfg(mobile)]
static PENDING: Mutex<Option<()>> = Mutex::new(None);

fn send(app: &AppHandle, ev: Value) {
    windows::to_mains(app, "update", ev);
}

/// Compare "3.4.0" with "v3.10.1" (negative: a is older).
pub fn compare_versions(a: &str, b: &str) -> i64 {
    let parts = |v: &str| -> Vec<i64> {
        v.trim_start_matches('v').split(['.', '-']).take(3).map(|n| n.parse::<i64>().unwrap_or(0)).collect()
    };
    let (pa, pb) = (parts(a), parts(b));
    for i in 0..3 {
        let (x, y) = (pa.get(i).copied().unwrap_or(0), pb.get(i).copied().unwrap_or(0));
        if x != y {
            return x - y;
        }
    }
    0
}

/// Can this installation replace itself with a new version?
pub fn can_self_update(app: &AppHandle) -> bool {
    if cfg!(mobile) || cfg!(debug_assertions) || PUBKEY.is_none_or(|k| k.trim().is_empty()) {
        return false;
    }
    if app.state::<App>().portable.is_some() {
        return false;
    }
    // Linux: only the AppImage updates itself; distribution packages are
    // updated by the package manager.
    if cfg!(target_os = "linux") && std::env::var_os("APPIMAGE").is_none() {
        return false;
    }
    true
}

/// The newest release on GitHub (version without "v"), None if there is none.
async fn latest_release() -> Result<Option<String>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let res = crate::net::client()
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if res.status().as_u16() == 404 {
        return Ok(None);
    }
    if !res.status().is_success() {
        return Err(format!("GitHub {}", res.status().as_u16()));
    }
    let json: Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(json["tag_name"].as_str().map(|t| t.trim_start_matches('v').to_string()))
}

/// Look for a new version; `manual` = the user asked (reports "current"
/// and errors too).
pub fn check_now(app: &AppHandle, manual: bool) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let current = app.package_info().version.to_string();
        let result = check(&app).await;
        match result {
            Ok(Some((version, can_install))) if compare_versions(&version, &current) > 0 => {
                send(&app, json!({ "state": "available", "version": version, "canInstall": can_install }));
            }
            Ok(_) => {
                if manual {
                    send(&app, json!({ "state": "current", "version": current }));
                }
            }
            Err(e) => {
                if manual {
                    send(&app, json!({ "state": "error", "error": e }));
                }
            }
        }
        CHECKING.store(false, Ordering::SeqCst);
    });
}

#[cfg(desktop)]
async fn check(app: &AppHandle) -> Result<Option<(String, bool)>, String> {
    use tauri_plugin_updater::UpdaterExt;
    if can_self_update(app) {
        let updater = app
            .updater_builder()
            .pubkey(PUBKEY.unwrap_or_default())
            .endpoints(vec![
                format!("https://github.com/{REPO}/releases/latest/download/latest.json").parse().map_err(|e| format!("{e}"))?,
            ])
            .map_err(|e| e.to_string())?
            .build()
            .map_err(|e| e.to_string())?;
        if let Some(update) = updater.check().await.map_err(|e| e.to_string())? {
            let v = update.version.clone();
            *PENDING.lock() = Some((update, None));
            return Ok(Some((v, true)));
        }
        return Ok(None);
    }
    Ok(latest_release().await?.map(|v| (v, false)))
}

#[cfg(mobile)]
async fn check(_app: &AppHandle) -> Result<Option<(String, bool)>, String> {
    Ok(latest_release().await?.map(|v| (v, false)))
}

/// Download the new version (or open the release page).
pub fn download(app: &AppHandle) {
    #[cfg(desktop)]
    {
        let pending = PENDING.lock().as_ref().map(|(u, _)| u.clone());
        let Some(update) = pending else {
            let _ = crate::open_url(app, RELEASES_URL);
            return;
        };
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            send(&app, json!({ "state": "downloading", "percent": 0 }));
            let mut got = 0usize;
            let a2 = app.clone();
            let res = update
                .download(
                    move |chunk, total| {
                        got += chunk;
                        if let Some(t) = total.filter(|t| *t > 0) {
                            let percent = (got as f64 / t as f64 * 100.0).round() as u64;
                            send(&a2, json!({ "state": "downloading", "percent": percent.min(100) }));
                        }
                    },
                    || {},
                )
                .await;
            match res {
                Ok(bytes) => {
                    let version = update.version.clone();
                    *PENDING.lock() = Some((update, Some(bytes)));
                    send(&app, json!({ "state": "ready", "version": version }));
                }
                Err(e) => send(&app, json!({ "state": "error", "error": e.to_string() })),
            }
        });
    }
    #[cfg(mobile)]
    {
        let _ = crate::open_url(app, RELEASES_URL);
    }
}

/// Install the downloaded version and restart.
pub fn install(app: &AppHandle) {
    #[cfg(desktop)]
    {
        let pending = PENDING.lock().take();
        if let Some((update, Some(bytes))) = pending {
            match update.install(bytes) {
                Ok(()) => app.restart(),
                Err(e) => send(app, json!({ "state": "error", "error": e.to_string() })),
            }
        }
    }
    #[cfg(mobile)]
    let _ = app;
}

#[cfg(test)]
mod tests {
    use super::compare_versions;

    #[test]
    fn versions() {
        assert!(compare_versions("3.4.1", "3.4.0") > 0);
        assert!(compare_versions("v3.10.0", "3.9.9") > 0);
        assert_eq!(compare_versions("3.4.0", "v3.4.0"), 0);
        assert!(compare_versions("3.4.0-beta", "3.4.1") < 0);
    }
}
