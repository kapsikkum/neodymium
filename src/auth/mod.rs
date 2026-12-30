pub mod api_keys;
pub mod password;
pub mod rate_limit;
pub mod session;

use std::sync::MutexGuard;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::db::{DbError, Store};

pub use api_keys::{
    create_api_key, format_scopes, list_api_keys, parse_scopes, revoke_api_key, verify_api_key,
    ApiScope, CreatedApiKey,
};
pub use password::{hash_password, verify_password, MAX_PASSWORD_LEN, MIN_PASSWORD_LEN};
pub use rate_limit::LoginRateLimiter;
pub use session::{
    authenticate_user, bootstrap_admin_from_env, change_password, create_session, delete_session,
    has_any_user, purge_expired_sessions, setup_first_admin, validate_session, verify_csrf,
    SESSION_TTL_SECS,
};

/// Errors produced by authentication, session, password, or API key operations.
#[derive(Debug, Error)]
pub enum AuthError {
    #[error("database error: {0}")]
    Db(#[from] DbError),
    #[error("fjall storage error: {0}")]
    Fjall(#[from] fjall::Error),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("password hashing error: {0}")]
    PasswordHash(String),
    #[error("invalid password: {0}")]
    InvalidPassword(String),
    #[error("invalid username: {0}")]
    InvalidUsername(String),
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("invalid api key scope: {0}")]
    InvalidScope(String),
    #[error("initial admin account is already configured")]
    AlreadyInitialized,
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("user not found")]
    UserNotFound,
}

pub(crate) fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn random_token_b64() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn lock_write(store: &Store) -> Result<MutexGuard<'_, ()>, AuthError> {
    store
        .write_lock()
        .lock()
        .map_err(|_| AuthError::Db(DbError::LockPoisoned))
}
