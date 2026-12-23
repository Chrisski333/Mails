//! Everything about messages: the backends of the account kinds, the
//! local cache, composing and parsing, and the mail service the windows
//! talk to.
//!
//! | module    | what it does                                           |
//! |-----------|--------------------------------------------------------|
//! | service   | the requests of the windows on top of the backends     |
//! | backend   | one interface over all account kinds                   |
//! | imap, pop3 + local, graph, gmail, jmap | the account kinds         |
//! | smtp      | sending for IMAP and POP3 accounts                     |
//! | conn, http| line connections (TLS) and API requests                |
//! | cache     | SQLite cache with full-text search (offline, search)   |
//! | mime, compose | reading and writing messages                       |
//! | search    | the search language and its server translations        |
//! | checks    | sender verification, look-alikes, risky attachments,   |
//! |           | unsubscribing, read receipts                           |
//! | rules     | rules and blocked senders                              |
//! | watch     | push notification of new mail                          |
//! | crypto    | OpenPGP and S/MIME                                     |

pub mod backend;
pub mod cache;
pub mod checks;
pub mod compose;
pub mod conn;
pub mod crypto;
pub mod gmail;
pub mod graph;
pub mod http;
pub mod imap;
pub mod impex;
pub mod jmap;
pub mod local;
pub mod mime;
pub mod pop3;
pub mod pst;
pub mod rules;
pub mod search;
pub mod service;
pub mod sieve;
pub mod smtp;
pub mod vacation;
pub mod watch;

use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use serde_json::{Value, json};
use service as svc;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

/// Strings of an argument that should be a list.
fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn index_arg(v: &Value) -> ApiResult<usize> {
    v.as_u64().map(|n| n as usize).ok_or_else(|| ApiError::msg("Invalid attachment"))
}

/// The mail:*, cache:* and rules:* channels.
pub async fn dispatch(ctx: &Ctx, channel: &str) -> ApiResult {
    let app = &ctx.app;
    let (a0, a1, a2) = (ctx.str(0), ctx.str(1), ctx.str(2));
    Ok(match channel {
        "mail:folders" => json!(svc::list_folders(app, &a0).await?),
        "mail:list" => svc::list_messages(app, &a0, &a1, ctx.arg(2).as_u64().unwrap_or(0), &ctx.str(3)).await?,
        "mail:get" => svc::get_message(app, &a0, &a1, ctx.arg(2), ctx.arg(3)).await?,
        "mail:flags" => {
            svc::set_flags(app, &a0, &a1, ctx.arg(2), ctx.arg(3)).await?;
            Value::Null
        }
        "mail:tags" => json!(svc::set_tags(app, &a0, &a1, ctx.arg(2), ctx.arg(3), ctx.arg(4)).await?),
        "mail:move" => svc::move_message(app, &a0, &a1, ctx.arg(2), &ctx.str(3)).await?,
        "mail:delete" => svc::delete_message(app, &a0, &a1, ctx.arg(2)).await?,
        "mail:restore" => svc::restore_message(app, &a0, &a1, ctx.arg(2), &ctx.str(3), &ctx.str(4)).await?,
        "mail:spam" => svc::mark_spam(app, &a0, &a1, ctx.arg(2), ctx.arg(3)).await?,
        "mail:notSpam" => svc::unmark_spam(app, &a0, &a1, ctx.arg(2), ctx.arg(3)).await?,
        "mail:send" => {
            svc::send_mail(app, &a0, ctx.arg(1)).await?;
            Value::Null
        }
        "mail:saveDraft" => svc::save_draft(app, &a0, ctx.arg(1), ctx.arg(2)).await?,
        "mail:deleteDraft" => {
            svc::delete_draft(app, &a0, ctx.arg(1)).await?;
            Value::Null
        }
        "mail:draftAttachments" => svc::draft_attachments(app, &a0, &a1, ctx.arg(2)).await?,
        "mail:createFolder" => json!(svc::create_folder(app, &a0, &a1, &a2).await?),
        "mail:renameFolder" => json!(svc::rename_folder(app, &a0, &a1, &a2).await?),
        "mail:deleteFolder" => {
            svc::delete_folder(app, &a0, &a1).await?;
            Value::Null
        }
        "mail:receipt" => json!(svc::answer_receipt(app, &a0, &a1, ctx.arg(2), crate::json::truthy(ctx.arg(3)), ctx.arg(4)).await?),
        "mail:smart" => svc::smart_list(app, &strings(ctx.arg(0)), &a1, &a2, ctx.arg(3)).await,
        "mail:contactHistory" => svc::contact_history(app, &strings(ctx.arg(0)), &strings(ctx.arg(1))).await,
        "rules:apply" => json!(svc::apply_rules(app, &a0).await?),
        "mail:cleanup" => json!(svc::cleanup(app, &a0).await?),
        "mail:emptyTrash" => json!(svc::empty_trash(app, &a0, &a1).await?),
        "mail:quota" => svc::quota(app, &a0).await?,
        "mail:unsubscribe" => svc::unsubscribe_from(app, &a0, &a1, ctx.arg(2)).await?,
        "mail:setOfflineFolder" => svc::set_offline_folder(app, &a0, &a1, crate::json::truthy(ctx.arg(2))).await?,
        "mail:offlineStatus" => svc::offline_status(app, &a0).await?,
        "mail:attachmentList" => svc::attachment_list(app, ctx.arg(0).as_array().map_or(&[][..], |v| &v[..])).await,
        "mail:saveAttachment" => {
            let (name, _, content) = svc::get_attachment(app, &a0, &a1, ctx.arg(2), index_arg(ctx.arg(3))?).await?;
            let Some(file) = crate::system::save_download_dialog(ctx, &crate::files::safe_file_name(&name)).await else { return Ok(json!(false)) };
            std::fs::write(&file, content)?;
            checks::mark_downloaded(&file);
            json!(true)
        }
        "mail:previewAttachment" => {
            let (name, ctype, content) = svc::get_attachment(app, &a0, &a1, ctx.arg(2), index_arg(ctx.arg(3))?).await?;
            let p = svc::preview_of(&name, &ctype, &content);
            if p["kind"] == "pdf" {
                // PDFs open in the system's viewer.
                let file = ctx.state().fresh_temp_dir()?.join(crate::files::safe_file_name_or(&name, "document.pdf"));
                std::fs::write(&file, &content)?;
                use tauri_plugin_opener::OpenerExt;
                let _ = app.opener().open_path(file.to_string_lossy(), None::<&str>);
            }
            p
        }
        "mail:saveAllAttachments" => {
            let Some(dir) = crate::system::folder_dialog(ctx).await else { return Ok(Value::Null) };
            let saved = svc::save_attachments_to(app, &[json!({ "accountId": a0, "folder": a1, "uid": ctx.arg(2) })], &dir).await?;
            json!({ "count": saved.len(), "folder": dir.to_string_lossy() })
        }
        "mail:saveAttachmentsTo" => {
            let Some(dir) = crate::system::folder_dialog(ctx).await else { return Ok(Value::Null) };
            let saved = svc::save_attachments_to(app, ctx.arg(0).as_array().map_or(&[][..], |v| &v[..]), &dir).await?;
            json!({ "count": saved.len(), "folder": dir.to_string_lossy() })
        }
        "accounts:test" => {
            let account = svc::open(app, &a0)?;
            svc::test_account(app, &account).await?;
            json!(true)
        }
        "masked:list" => jmap::masked_list(&svc::open(app, &a0)?).await?,
        "masked:create" => jmap::masked_create(&svc::open(app, &a0)?, ctx.arg(1)).await?,
        "masked:setState" => {
            jmap::masked_set_state(&svc::open(app, &a0)?, &a1, &a2).await?;
            json!(true)
        }
        "vacation:get" => vacation::get(app, &svc::open(app, &a0)?, ctx.arg(1)).await?,
        "vacation:set" => {
            let account = svc::open(app, &a0)?;
            let server = ctx.arg(2);
            vacation::set(app, &account, ctx.arg(1), server).await?;
            // Another Sieve server than the incoming one: remember it.
            let host = server["host"].as_str().unwrap_or_default().trim();
            if !host.is_empty() && vacation::method_of(&account) == "sieve" {
                let port = server["port"].as_u64().or_else(|| server["port"].as_str().and_then(|p| p.parse().ok())).unwrap_or(4190);
                svc::store(app)?.save_account(&json!({ "id": a0, "sieve": { "host": host, "port": port } }))?;
            }
            json!(true)
        }
        "mail:exportFolder" | "mail:exportAccount" => {
            // Export a folder or a whole account as mbox or Outlook data file.
            let account = channel == "mail:exportAccount";
            let (name, format) = if account { (a1.clone(), a2.clone()) } else { (a2.clone(), ctx.str(3)) };
            let pst = format == "pst";
            let base = crate::files::safe_file_name_or(&name, if account { "Mails" } else { "mailbox" });
            let target = if pst || !account {
                let ext = if pst { "pst" } else { "mbox" };
                let filter: (&str, &[&str]) = if pst { ("Outlook (.pst)", &["pst"]) } else { ("mbox", &["mbox"]) };
                crate::system::save_dialog(ctx, &format!("{base}.{ext}"), Some(filter)).await
            } else {
                crate::system::folder_dialog(ctx).await
            };
            let Some(target) = target else { return Ok(Value::Null) };
            let (window, label) = (ctx.window.clone(), ctx.window.label().to_string());
            let report = move |done: usize, total: usize| {
                use tauri::Emitter;
                let _ = window.emit_to(label.as_str(), "progress", json!({ "done": done, "total": total }));
            };
            let r = if account {
                impex::export_account(app, &a0, &target, pst, &name, &report).await
            } else {
                impex::export_folder(app, &a0, &a1, &target, pst, &name, &report).await
            };
            match r {
                Ok(count) => json!({ "count": count }),
                Err(e) if e.code == "CANCELLED" => json!({ "cancelled": true }),
                Err(e) => return Err(e),
            }
        }
        "mail:exportCancel" => {
            impex::CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
            json!(true)
        }
        "mail:importMessages" | "mail:importDropped" => {
            let files: Vec<PathBuf> = if channel == "mail:importDropped" {
                // Dropped files were copied by the window into allowed temp paths.
                strings(ctx.arg(2)).iter().map(PathBuf::from).filter(|p| ctx.state().path_allowed(p) && impex::importable(p)).collect()
            } else if crate::json::truthy(ctx.arg(2)) {
                crate::system::folder_dialog(ctx).await.into_iter().collect()
            } else {
                crate::system::open_dialog_many(ctx, Some(("E-Mail (mbox, eml, emlx)", &["mbox", "eml", "emlx", "*"]))).await
            };
            if files.is_empty() {
                return Ok(if channel == "mail:importDropped" { json!(0) } else { Value::Null });
            }
            let (window, label) = (ctx.window.clone(), ctx.window.label().to_string());
            let report = move |done: usize, total: usize| {
                use tauri::Emitter;
                let _ = window.emit_to(label.as_str(), "progress", json!({ "done": done, "total": total }));
            };
            json!(impex::import_files(app, &a0, &a1, &files, &report).await?)
        }
        "accounts:thunderbirdProfiles" => json!(impex::thunderbird_profiles()),
        "accounts:importThunderbird" => {
            let profile = match ctx.arg(0).as_str().filter(|s| !s.is_empty()) {
                Some(p) => PathBuf::from(p),
                None => match crate::system::folder_dialog(ctx).await {
                    Some(p) => p,
                    None => return Ok(Value::Null),
                },
            };
            if !profile.join("prefs.js").is_file() {
                return Err(ApiError::new("No Thunderbird profile", "NO_PROFILE"));
            }
            let added = impex::import_thunderbird(app, &profile)?;
            watch::sync(app);
            json!(added)
        }
        "attachments:confirmRisk" => {
            // A risky attachment is about to be saved or opened: ask first.
            let lang = ctx.state().language();
            let tr = |k: &str| crate::i18n::tr(&lang, k);
            let detail: String = a1.chars().take(4000).collect();
            let title = tr(if a0 == "danger" { "riskSaveTitleDanger" } else { "riskSaveTitle" });
            json!(crate::system::confirm(ctx, true, &title, &format!("{detail}\n\n{}", tr("riskSaveAdvice")), &tr("riskSaveAnyway"), &tr("cancel")).await)
        }
        "cache:folders" => svc::cached_folders(app, &a0).await?,
        "cache:list" => svc::cached_list(app, &a0, &a1).await?,
        "cache:search" => svc::search_all(app, &strings(ctx.arg(0)), &a1).await?,
        "cache:stats" => svc::cache_stats().await,
        "cache:clear" => {
            svc::clear_cache().await;
            crate::sysindex::update_soon(app);
            Value::Null
        }
        _ => return Err(ApiError::new(format!("Unknown request: {channel}"), "NOT_AVAILABLE")),
    })
}

pub async fn account_saved(app: &AppHandle, before: Option<&Value>, id: &str) {
    svc::account_saved(app, before, id).await;
    watch::restart(app, id);
}

pub async fn account_deleted(app: &AppHandle, id: &str) {
    svc::account_deleted(app, id).await;
    crate::contacts::unlink(app, id);
}

/// Most messages written for one drag out of the window.
const MAX_DRAG_OUT: usize = 200;

/// Messages dragged out of the list: each is written as an .eml file into
/// a private temporary folder and the system's own file drag is started
/// with them, so they can be dropped on the desktop, into a file manager or
/// onto another program. (Inside the window the folders of the sidebar take
/// the drag as a move; the window recognises it without the files.)
pub async fn drag_messages(ctx: &Ctx) -> ApiResult {
    let refs: Vec<Value> = ctx.arg(0).as_array().cloned().unwrap_or_default().into_iter().take(MAX_DRAG_OUT).collect();
    let dir = ctx.state().fresh_temp_dir()?;
    let mut files = Vec::new();
    let mut used = std::collections::HashSet::new();
    for r in refs {
        let (Some(account), Some(folder)) = (r["accountId"].as_str(), r["folder"].as_str()) else { continue };
        if r["uid"].is_null() {
            continue;
        }
        // A message that cannot be read is left out.
        let Ok(raw) = svc::raw_message(&ctx.app, account, folder, &r["uid"]).await else { continue };
        let subject = r["subject"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
        let base: String = crate::files::safe_file_name_or(&subject, "Message").chars().take(100).collect::<String>().trim().to_string();
        let base = if base.is_empty() { "Message".to_string() } else { base };
        let mut name = format!("{base}.eml");
        let mut i = 2;
        while !used.insert(name.to_lowercase()) {
            name = format!("{base} ({i}).eml");
            i += 1;
        }
        let file = dir.join(&name);
        crate::store::write_atomic(&file, &raw)?;
        files.push(file);
    }
    if files.is_empty() {
        return Ok(Value::Null);
    }
    start_file_drag(ctx, files);
    Ok(Value::Null)
}

/// Start the system's file drag (on the main thread, as the platforms require).
#[cfg(desktop)]
fn start_file_drag(ctx: &Ctx, files: Vec<PathBuf>) {
    let window = ctx.window.clone();
    let _ = ctx.window.run_on_main_thread(move || {
        let icon = drag::Image::Raw(include_bytes!("../../icons/64x64.png").to_vec());
        let item = drag::DragItem::Files(files);
        let done = |_result: drag::DragResult, _pos: drag::CursorPosition| {};
        #[cfg(target_os = "linux")]
        let result = window.gtk_window().map_err(|e| e.to_string()).and_then(|w| drag::start_drag(&w, item, icon, done, drag::Options::default()).map_err(|e| e.to_string()));
        #[cfg(not(target_os = "linux"))]
        let result = drag::start_drag(&window, item, icon, done, drag::Options::default()).map_err(|e| e.to_string());
        if let Err(e) = result {
            log::warn!("drag out failed: {e}");
        }
    });
}

/// Phones and tablets have no file drag out of an app.
#[cfg(mobile)]
fn start_file_drag(_ctx: &Ctx, _files: Vec<PathBuf>) {}

/// Settings changed: the "push" setting starts or stops watchers.
pub fn settings_changed(app: &AppHandle) {
    watch::sync(app);
    crate::contacts::start(app);
    crate::scheduler::start(app);
}

/// An .eml file opened with the program.
pub fn open_eml_file(app: &AppHandle, file: PathBuf) {
    svc::open_file(app, file);
}

/// Start the background services (once the settings can be read).
pub fn start(app: &AppHandle) {
    let state = app.state::<crate::state::App>();
    cache::init(state.data_dir.join("mailcache"));
    watch::sync(app);
}

pub fn shutdown(_app: &AppHandle) {
    watch::stop_all();
}

/// One page of a list (newest first already).
pub fn page_of<T>(all: Vec<T>, page: u64, size: Option<u64>) -> Vec<T> {
    let (start, end) = crate::store::page_range(page, size);
    let take = end.map_or(usize::MAX, |e| e.saturating_sub(start) as usize);
    all.into_iter().skip(start as usize).take(take).collect()
}
