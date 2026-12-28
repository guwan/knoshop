//! 统一错误：KSH- 错误码 + HTTP 状态，序列化为规范 §8.1 的错误体。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use std::collections::BTreeMap;

pub const CODE_VALIDATION: &str = "KSH-4220";
pub const CODE_UNAUTHORIZED: &str = "KSH-4010";
pub const CODE_FORBIDDEN: &str = "KSH-4030";
pub const CODE_NOT_FOUND: &str = "KSH-4040";
pub const CODE_RATE_LIMITED: &str = "KSH-4290";
pub const CODE_HOST_KEY_CHANGED: &str = "KSH-3202";
pub const CODE_TARGET_UNREACHABLE: &str = "KSH-3201";
pub const CODE_SCRIPT_CHECKSUM: &str = "KSH-4512";
pub const CODE_CONFLICT: &str = "KSH-4090";
pub const CODE_JOB_LOCKED: &str = "KSH-5201";
pub const CODE_CATALOG_UNAVAILABLE: &str = "KSH-5301";
pub const CODE_INTERNAL: &str = "KSH-5000";

#[derive(Debug, Clone, Serialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
    pub details: BTreeMap<String, serde_json::Value>,
    #[serde(rename = "traceId")]
    pub trace_id: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct AppError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub details: BTreeMap<String, serde_json::Value>,
}

impl AppError {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.to_string(),
            message: message.into(),
            details: BTreeMap::new(),
        }
    }

    pub fn with_detail(mut self, key: &str, value: impl Into<serde_json::Value>) -> Self {
        self.details.insert(key.to_string(), value.into());
        self
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, CODE_NOT_FOUND, message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, CODE_VALIDATION, message)
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, CODE_VALIDATION, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, CODE_UNAUTHORIZED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, CODE_FORBIDDEN, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, CODE_CONFLICT, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, CODE_INTERNAL, message)
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(value: rusqlite::Error) -> Self {
        AppError::internal(format!("database error: {value}"))
    }
}

impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        AppError::internal(format!("io error: {value}"))
    }
}

impl From<serde_json::Error> for AppError {
    fn from(value: serde_json::Error) -> Self {
        AppError::internal(format!("json error: {value}"))
    }
}

impl From<serde_yaml::Error> for AppError {
    fn from(value: serde_yaml::Error) -> Self {
        AppError::internal(format!("yaml error: {value}"))
    }
}

impl From<reqwest::Error> for AppError {
    fn from(value: reqwest::Error) -> Self {
        AppError::internal(format!("http error: {value}"))
    }
}

impl From<russh::Error> for AppError {
    fn from(value: russh::Error) -> Self {
        AppError::internal(format!("ssh error: {value}"))
    }
}

impl From<russh_sftp::client::error::Error> for AppError {
    fn from(value: russh_sftp::client::error::Error) -> Self {
        AppError::internal(format!("sftp error: {value}"))
    }
}

impl From<url::ParseError> for AppError {
    fn from(value: url::ParseError) -> Self {
        AppError::internal(format!("url error: {value}"))
    }
}

impl From<base64::DecodeError> for AppError {
    fn from(value: base64::DecodeError) -> Self {
        AppError::internal(format!("base64 error: {value}"))
    }
}

impl From<argon2::password_hash::Error> for AppError {
    fn from(value: argon2::password_hash::Error) -> Self {
        AppError::internal(format!("password hash error: {value}"))
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let body = ApiErrorBody {
            code: self.code,
            message: self.message,
            details: self.details,
            trace_id: uuid::Uuid::now_v7().to_string(),
        };
        (self.status, Json(body)).into_response()
    }
}

pub type AppResult<T> = Result<T, AppError>;
