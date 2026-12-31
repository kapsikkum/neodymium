use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::auth::AuthError;
use crate::db::DbError;
use crate::dht::DhtError;
use crate::sites::SiteError;

/// Unified HTTP error response converted to JSON `{ "error": "..." }`.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
    pub retry_after: Option<u64>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub fn too_many_requests(retry_after: u64) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            message: format!("too many login attempts; retry after {retry_after}s"),
            retry_after: Some(retry_after),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut resp = (
            self.status,
            Json(ErrorBody {
                error: &self.message,
            }),
        )
            .into_response();
        if let Some(secs) = self.retry_after {
            if let Ok(val) = secs.to_string().parse() {
                resp.headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, val);
            }
        }
        resp
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::InvalidRecord(msg) => {
                tracing::warn!(error = %msg, "invalid or corrupt database record");
                Self::bad_request("invalid or corrupt record")
            }
            other => {
                tracing::error!(error = %other, "database error in HTTP handler");
                Self::internal("internal storage error")
            }
        }
    }
}

impl From<AuthError> for ApiError {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::AlreadyInitialized => Self::conflict(err.to_string()),
            AuthError::InvalidCredentials => Self::unauthorized("invalid credentials"),
            AuthError::UserNotFound => Self::not_found("user not found"),
            AuthError::InvalidPassword(msg)
            | AuthError::InvalidUsername(msg)
            | AuthError::InvalidInput(msg)
            | AuthError::InvalidScope(msg) => Self::bad_request(msg),
            AuthError::Db(db) => Self::from(db),
            other => {
                tracing::error!(error = %other, "auth error in HTTP handler");
                Self::internal("authentication processing error")
            }
        }
    }
}

impl From<SiteError> for ApiError {
    fn from(err: SiteError) -> Self {
        match err {
            SiteError::NotFound(slug) => Self::not_found(format!("site {slug:?} not found")),
            SiteError::Yaml(_)
            | SiteError::InvalidSlug(_)
            | SiteError::InvalidUrl(_, _)
            | SiteError::InvalidRegex { .. }
            | SiteError::InvalidSelector { .. }
            | SiteError::InvalidCategory { .. }
            | SiteError::InvalidField(_) => Self::bad_request(err.to_string()),
            SiteError::Store(db) => Self::from(db),
            other => {
                tracing::warn!(error = %other, "upstream site error in HTTP handler");
                Self::new(StatusCode::BAD_GATEWAY, "upstream site request failed")
            }
        }
    }
}

impl From<DhtError> for ApiError {
    fn from(err: DhtError) -> Self {
        match err {
            DhtError::Db(db) => Self::from(db),
            DhtError::InvalidInfoHash(msg) => Self::bad_request(msg),
            other => {
                tracing::warn!(error = %other, "DHT error in HTTP handler");
                Self::new(StatusCode::BAD_GATEWAY, "DHT operation failed")
            }
        }
    }
}
