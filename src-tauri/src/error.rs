//! The error that reaches the window.
//!
//! Every command answers either with JSON data or with an [`ApiError`]:
//! an English message, a `code` the window translates (see
//! `ui/shared/i18n.js`, `ERROR_TEXTS`) and the values to fill in (`vars`:
//! account address, server answer, …). The bridge (`ui/bridge.js`) passes
//! the object on unchanged, so `I18N.errorText` can find the code.

use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize)]
pub struct ApiError {
    pub message: String,
    pub code: String,
    pub vars: Option<Map<String, Value>>,
}

impl ApiError {
    /// An error with a code the window knows.
    pub fn new(message: impl Into<String>, code: &str) -> Self {
        Self { message: message.into(), code: code.to_string(), vars: None }
    }
    /// An error without a code (shown with its English message).
    pub fn msg(message: impl Into<String>) -> Self {
        Self::new(message, "")
    }
    /// Add a value to fill into the translated text.
    pub fn var(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.vars.get_or_insert_with(Map::new).insert(key.to_string(), value.into());
        self
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code.is_empty() { write!(f, "{}", self.message) } else { write!(f, "{} [{}]", self.message, self.code) }
    }
}

impl std::error::Error for ApiError {}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        match e.downcast::<ApiError>() {
            Ok(api) => api,
            Err(other) => ApiError::msg(format!("{other:#}")),
        }
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::msg(e.to_string())
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        ApiError::msg(format!("Invalid data: {e}"))
    }
}

pub type ApiResult<T = Value> = Result<T, ApiError>;

/// Shorthand: `bail_code!("text", "CODE")` returns an [`ApiError`].
#[macro_export]
macro_rules! fail {
    ($msg:expr, $code:expr) => {
        return Err($crate::error::ApiError::new($msg, $code).into())
    };
    ($msg:expr) => {
        return Err($crate::error::ApiError::msg($msg).into())
    };
}
