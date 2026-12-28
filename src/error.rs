use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error(pub StatusCode, pub &'static str);

impl Error {
    pub fn input(message: &'static str) -> Self {
        Self(StatusCode::BAD_REQUEST, message)
    }
    pub fn conflict(message: &'static str) -> Self {
        Self(StatusCode::CONFLICT, message)
    }
    pub const AUTH: Self = Self(StatusCode::UNAUTHORIZED, "unauthorized");
    pub const MISSING: Self = Self(StatusCode::NOT_FOUND, "not_found");
    pub const LIMIT: Self = Self(StatusCode::TOO_MANY_REQUESTS, "rate_limit");

    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "Request failed");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "internal")
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if matches!(error, sqlx::Error::RowNotFound) {
            Self::MISSING
        } else {
            Self::internal(error)
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::internal(error)
    }
}

impl From<opendal::Error> for Error {
    fn from(error: opendal::Error) -> Self {
        if error.kind() == opendal::ErrorKind::NotFound {
            Self::MISSING
        } else {
            tracing::warn!(kind = ?error.kind(), "Storage request failed");
            Self(StatusCode::BAD_GATEWAY, "storage_failed")
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for Error {}
