use crate::api::Ctx;
use crate::error::{ApiError, ApiResult};
use serde_json::{Value, json};
use tauri::AppHandle;
pub fn built_in_clients() -> Value { json!({ "google": false, "microsoft": false }) }
pub async fn sign_in_for_account(_ctx: &Ctx, _p: &str, _e: &str, _a: &str) -> ApiResult { Err(ApiError::new("not yet", "NOT_AVAILABLE")) }
pub fn deep_link(_app: &AppHandle, _url: &str) {}
