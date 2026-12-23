//! Send later, "Undo send" and snooze.
//!
//! Jobs live in `scheduled.json` in the data folder, so they survive a
//! restart:
//!
//! * `send`   – a message to send at `at` (ms). Its attachments are copied
//!   into `outbox/<job>/` at once, so the originals may change or go away.
//!   `undo: true` marks a message held back for a few seconds for "Undo
//!   send": such jobs are not listed, can be taken back into the composer,
//!   and go out before the program ends.
//! * `snooze` – a message moved into the "Snoozed" folder; at `at` it comes
//!   back to its folder as unread. Found again by its Message-ID, because
//!   UIDs change with every move.
//!
//! A failing job is tried again five minutes later; the window hears of
//! every outcome through the event "scheduled" ({ type: changed | sent |
//! returned | error }).

use crate::error::{ApiError, ApiResult};
use crate::state::App;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// The jobs (loaded on first use).
static JOBS: Mutex<Option<Vec<Value>>> = Mutex::new(None);
/// Only one run at a time.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The job being sent right now (cannot be taken back any more).
static CURRENT: Mutex<String> = Mutex::new(String::new());
/// Wakes the timer loop when jobs change.
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// The held messages were sent before the end already.
static FLUSHED: AtomicBool = AtomicBool::new(false);

const RETRY_MS: i64 = 5 * 60 * 1000;

fn file(app: &AppHandle) -> PathBuf {
    app.state::<App>().data_dir.join("scheduled.json")
}

fn outbox(app: &AppHandle, id: &str) -> PathBuf {
    app.state::<App>().data_dir.join("outbox").join(id)
}

fn with<T>(app: &AppHandle, f: impl FnOnce(&mut Vec<Value>) -> T) -> T {
    let mut guard = JOBS.lock();
    let jobs = guard.get_or_insert_with(|| {
        let list: Vec<Value> = std::fs::read(file(app)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Attachments in the outbox may be read again after a restart.
        let state = app.state::<App>();
        for j in &list {
            for a in j["mail"]["attachments"].as_array().into_iter().flatten() {
                if let Some(p) = a["path"].as_str() {
                    state.allow_path(std::path::Path::new(p));
                }
            }
        }
        list
    });
    f(jobs)
}

fn save(app: &AppHandle) {
    let data = with(app, |j| serde_json::to_vec_pretty(j).unwrap_or_default());
    let _ = crate::store::write_atomic(&file(app), &data);
    crate::windows::to_all(app, "scheduled", json!({ "type": "changed" }));
    WAKE.notify_one();
}

fn event(app: &AppHandle, payload: Value) {
    crate::windows::to_all(app, "scheduled", payload.clone());
    if payload["type"] == "returned" || payload["type"] == "sent" {
        crate::windows::to_all(app, "mail:changed", json!({ "accountId": payload["accountId"] }));
    }
}

/// The waiting jobs for the window (without the message body).
pub fn list(app: &AppHandle) -> Value {
    with(app, |jobs| {
        json!(jobs
            .iter()
            .filter(|j| !crate::json::truthy(&j["undo"]))
            .map(|j| {
                let mut out = j.clone();
                let to = j["mail"]["to"].clone();
                if let Some(o) = out.as_object_mut() {
                    o.remove("mail");
                    o.insert("to".into(), if to.is_null() { json!("") } else { to });
                }
                out
            })
            .collect::<Vec<_>>())
    })
}

/// Send a message later (or after the "Undo send" delay). Returns the job id.
pub fn schedule_send(app: &AppHandle, account: &str, message: &Value, at: i64, undo: bool) -> ApiResult<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let dir = outbox(app, &id);
    let state = app.state::<App>();
    let mut attachments = Vec::new();
    for (i, a) in message["attachments"].as_array().into_iter().flatten().enumerate() {
        let src = PathBuf::from(a["path"].as_str().unwrap_or_default());
        if !state.path_allowed(&src) {
            return Err(ApiError::new("An attachment cannot be read.", "ATTACHMENT_MISSING").var("name", src.display().to_string()));
        }
        let name = a["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        std::fs::create_dir_all(&dir)?;
        let copy = dir.join(format!("{i}-{}", crate::files::safe_file_name(&name)));
        std::fs::copy(&src, &copy).map_err(|_| ApiError::new("An attachment cannot be read.", "ATTACHMENT_MISSING").var("name", name.clone()))?;
        state.allow_path(&copy);
        attachments.push(json!({ "path": copy.to_string_lossy(), "name": name }));
    }
    let mut mail = message.clone();
    mail["attachments"] = json!(attachments);
    let mut job = json!({ "id": id, "type": "send", "accountId": account, "at": at, "subject": message["subject"].as_str().unwrap_or_default(), "mail": mail });
    if undo {
        job["undo"] = json!(true);
    }
    with(app, |jobs| jobs.push(job));
    save(app);
    Ok(id)
}

/// Snooze: move the message away now, bring it back at `at`.
pub async fn snooze(app: &AppHandle, account: &str, folder: &str, uid: &Value, at: i64, info: &Value) -> ApiResult<()> {
    use crate::mail::service as svc;
    let message_id = info["messageId"].as_str().unwrap_or_default();
    if message_id.is_empty() {
        return Err(ApiError::new("This message has no Message-ID and cannot be snoozed.", "NO_MESSAGE_ID"));
    }
    let target = svc::ensure_folder(app, account, svc::SNOOZE_FOLDER).await?;
    svc::move_message(app, account, folder, uid, &target).await?;
    let job = json!({ "id": uuid::Uuid::new_v4().to_string(), "type": "snooze", "accountId": account, "at": at, "messageId": message_id,
        "folder": target, "returnTo": folder, "subject": info["subject"].as_str().unwrap_or_default() });
    with(app, |jobs| jobs.push(job));
    save(app);
    Ok(())
}

/// Cancel a job: a snoozed message comes back at once, a message to send
/// is dropped with its attachments.
pub async fn cancel(app: &AppHandle, id: &str) -> ApiResult<()> {
    let kind = with(app, |jobs| jobs.iter().find(|j| j["id"] == id).map(|j| j["type"].as_str().unwrap_or_default().to_string()));
    match kind.as_deref() {
        None => {}
        Some("snooze") => {
            with(app, |jobs| {
                if let Some(j) = jobs.iter_mut().find(|j| j["id"] == id) {
                    j["at"] = json!(0);
                }
            });
            save(app);
            run_due(app).await;
        }
        Some(_) => {
            with(app, |jobs| jobs.retain(|j| j["id"] != id));
            let _ = std::fs::remove_dir_all(outbox(app, id));
            save(app);
        }
    }
    Ok(())
}

/// "Undo send": the held message back into the composer (null when it is
/// already on its way).
pub fn take_back(app: &AppHandle, id: &str) -> Value {
    if *CURRENT.lock() == id {
        return Value::Null;
    }
    let job = with(app, |jobs| {
        let i = jobs.iter().position(|j| j["id"] == id && j["type"] == "send" && crate::json::truthy(&j["undo"]))?;
        Some(jobs.remove(i))
    });
    let Some(job) = job else { return Value::Null };
    save(app);
    let mut mail = job["mail"].clone();
    if let Some(list) = mail["attachments"].as_array_mut() {
        for a in list {
            let size = std::fs::metadata(a["path"].as_str().unwrap_or_default()).map(|m| m.len()).unwrap_or(0);
            a["size"] = json!(size);
        }
    }
    json!({ "accountId": job["accountId"], "mail": mail })
}

fn has_held(app: &AppHandle) -> bool {
    with(app, |jobs| jobs.iter().any(|j| j["type"] == "send" && crate::json::truthy(&j["undo"])))
}

/// Outbox folders of jobs that no longer exist (older than a week).
fn clean_outbox(app: &AppHandle) {
    let root = app.state::<App>().data_dir.join("outbox");
    let Ok(dirs) = std::fs::read_dir(&root) else { return };
    let waiting: Vec<String> = with(app, |jobs| jobs.iter().filter_map(|j| j["id"].as_str().map(str::to_string)).collect());
    for d in dirs.flatten() {
        let name = d.file_name().to_string_lossy().into_owned();
        let old = d.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e > Duration::from_secs(7 * 86400));
        if !waiting.contains(&name) && old {
            let _ = std::fs::remove_dir_all(d.path());
        }
    }
}

async fn run(app: &AppHandle, job: &Value) -> ApiResult<()> {
    use crate::mail::service as svc;
    let account = job["accountId"].as_str().unwrap_or_default();
    if job["type"] == "send" {
        svc::send_mail(app, account, &job["mail"]).await?;
        let _ = std::fs::remove_dir_all(outbox(app, job["id"].as_str().unwrap_or_default()));
        event(app, json!({ "type": "sent", "subject": job["subject"], "id": job["id"], "undo": crate::json::truthy(&job["undo"]), "accountId": account }));
    } else if job["type"] == "snooze" {
        let (folder, back_to, message_id) = (job["folder"].as_str().unwrap_or_default(), job["returnTo"].as_str().unwrap_or_default(), job["messageId"].as_str().unwrap_or_default());
        let acc = svc::open(app, account)?;
        let backend = crate::mail::backend::Backend::new(app, &acc);
        let uid = backend.find_by_message_id(folder, message_id).await?;
        if !uid.is_null() {
            let mut back = svc::move_message(app, account, folder, &uid, back_to).await?;
            if back.is_null() {
                back = backend.find_by_message_id(back_to, message_id).await.unwrap_or(Value::Null);
            }
            if !back.is_null() {
                let _ = svc::set_flags(app, account, back_to, &back, &json!({ "seen": false })).await;
            }
        }
        event(app, json!({ "type": "returned", "subject": job["subject"], "accountId": account }));
    }
    Ok(())
}

/// Run every job that is due.
pub async fn run_due(app: &AppHandle) {
    let _running = RUNNING.lock().await;
    let now = crate::json::now_ms();
    let due: Vec<Value> = with(app, |jobs| jobs.iter().filter(|j| j["at"].as_i64().unwrap_or(0) <= now).cloned().collect());
    for job in due {
        let id = job["id"].as_str().unwrap_or_default().to_string();
        // Taken back or cancelled meanwhile?
        if !with(app, |jobs| jobs.iter().any(|j| j["id"] == id)) {
            continue;
        }
        *CURRENT.lock() = id.clone();
        let result = run(app, &job).await;
        CURRENT.lock().clear();
        match result {
            Ok(()) => with(app, |jobs| jobs.retain(|j| j["id"] != id)),
            Err(e) => {
                with(app, |jobs| {
                    if let Some(j) = jobs.iter_mut().find(|j| j["id"] == id) {
                        j["at"] = json!(crate::json::now_ms() + RETRY_MS);
                        j["error"] = json!(e.message);
                        if let Some(o) = j.as_object_mut() {
                            o.remove("undo");
                        }
                    }
                });
                event(app, json!({ "type": "error", "subject": job["subject"], "error": e.message, "id": id }));
            }
        }
        save(app);
    }
}

/// Start the timer (5 seconds after the start, so the window comes first).
pub fn start(app: &AppHandle) {
    clean_outbox(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            run_due(&app).await;
            let now = crate::json::now_ms();
            let next = with(&app, |jobs| jobs.iter().filter_map(|j| j["at"].as_i64()).min()).unwrap_or(i64::MAX).min(now + 60_000);
            let wait = Duration::from_millis((next - now).clamp(1000, 60_000) as u64);
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = WAKE.notified() => {}
            }
        }
    });
}

/// Before the program ends: messages held for "Undo send" go out now
/// (at most 20 seconds), then the program ends. True: the end waits.
pub fn flush_before_exit(app: &AppHandle) -> bool {
    if FLUSHED.swap(true, Ordering::SeqCst) || !has_held(app) {
        return false;
    }
    with(app, |jobs| {
        for j in jobs.iter_mut().filter(|j| j["type"] == "send" && crate::json::truthy(&j["undo"])) {
            j["at"] = json!(0);
        }
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = tokio::time::timeout(Duration::from_secs(20), run_due(&app)).await;
        app.exit(0);
    });
    true
}

pub async fn dispatch(ctx: &crate::api::Ctx, channel: &str) -> ApiResult {
    let app = &ctx.app;
    let at = |i: usize| ctx.arg(i).as_i64().or_else(|| ctx.arg(i).as_f64().map(|f| f as i64)).unwrap_or(0);
    Ok(match channel {
        "schedule:send" => json!(schedule_send(app, &ctx.str(0), ctx.arg(1), at(2), crate::json::truthy(&ctx.arg(3)["undo"]))?),
        "schedule:takeBack" => take_back(app, &ctx.str(0)),
        "schedule:snooze" => {
            snooze(app, &ctx.str(0), &ctx.str(1), ctx.arg(2), at(3), ctx.arg(4)).await?;
            Value::Null
        }
        "schedule:list" => list(app),
        "schedule:cancel" => {
            cancel(app, &ctx.str(0)).await?;
            Value::Null
        }
        _ => return Err(ApiError::new(format!("Unknown request: {channel}"), "NOT_AVAILABLE")),
    })
}
