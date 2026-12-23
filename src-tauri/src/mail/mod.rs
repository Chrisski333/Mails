pub mod mime;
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
