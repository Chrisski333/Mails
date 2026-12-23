pub mod mime;
pub mod rules;
pub mod checks;
pub mod cache;
pub mod backend;
pub mod jmap;
pub mod gmail;
pub mod http;
pub mod graph;
pub mod imap;
pub mod local;
pub mod search;
pub mod conn;
pub mod smtp;
pub mod pop3;
pub mod compose;
use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use serde_json::Value;
use std::path::PathBuf;
use tauri::AppHandle;
pub async fn dispatch(_ctx: &Ctx, channel: &str) -> ApiResult { Err(ApiError::new(format!("Unknown request: {channel}"), "NOT_AVAILABLE")) }
pub async fn account_saved(_app: &AppHandle, _before: Option<&Value>, _id: &str) {}
pub async fn account_deleted(_app: &AppHandle, _id: &str) {}
pub async fn drag_messages(_ctx: &Ctx) -> ApiResult { Ok(Value::Null) }
pub fn settings_changed(_app: &AppHandle) {}
pub fn open_eml_file(_app: &AppHandle, _file: PathBuf) {}
pub fn start(_app: &AppHandle) {}
pub fn shutdown(_app: &AppHandle) {}

/// One page of a list (newest first already).
pub fn page_of<T>(all: Vec<T>, page: u64, size: Option<u64>) -> Vec<T> {
    let (start, end) = crate::store::page_range(page, size);
    let take = end.map_or(usize::MAX, |e| e.saturating_sub(start) as usize);
    all.into_iter().skip(start as usize).take(take).collect()
}
