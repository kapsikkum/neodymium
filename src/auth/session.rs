use chrono::Utc;
use subtle::ConstantTimeEq;

use crate::config::Config;
use crate::db::{decode_u64, encode_u64, DbError, SessionRecord, Store, UserRecord};

use super::password::{hash_password, verify_dummy_password, verify_password};
use super::{lock_write, random_token_b64, sha256_hex, AuthError};

/// Default session lifetime (7 days in seconds).
pub const SESSION_TTL_SECS: i64 = 7 * 24 * 3600;

const USER_SEQ_KEY: &str = "users_seq";
const MAX_USERNAME_LEN: usize = 64;
const LAST_SEEN_THROTTLE_SECS: i64 = 60;

fn normalize_username(raw: &str) -> Result<(String, String), AuthError> {
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err(AuthError::InvalidUsername("must not be empty".to_string()));
    }
    if len > MAX_USERNAME_LEN {
        return Err(AuthError::InvalidUsername(format!(
            "must be at most {MAX_USERNAME_LEN} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(AuthError::InvalidUsername(
            "must not contain control characters".to_string(),
        ));
    }
    Ok((trimmed.to_string(), trimmed.to_lowercase()))
}

fn load_user(store: &Store, user_id: u64) -> Result<Option<UserRecord>, AuthError> {
    let Some(raw) = store.keyspaces().users.get(encode_u64(user_id))? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&raw)?))
}

fn has_any_user_unlocked(store: &Store) -> Result<bool, AuthError> {
    Ok(store.keyspaces().users.iter().next().is_some())
}

/// Return `true` if at least one user account exists in the store.
pub fn has_any_user(store: &Store) -> Result<bool, AuthError> {
    has_any_user_unlocked(store)
}

/// Bootstrap an initial admin account from `cfg.admin_user` and `cfg.admin_password`
/// when no users exist yet. Returns `Ok(true)` only if an account was created.
pub fn bootstrap_admin_from_env(store: &Store, cfg: &Config) -> Result<bool, AuthError> {
    let (Some(username), Some(password)) =
        (cfg.admin_user.as_deref(), cfg.admin_password.as_deref())
    else {
        return Ok(false);
    };

    if has_any_user(store)? {
        return Ok(false);
    }

    match setup_first_admin(store, username, password) {
        Ok(_) => Ok(true),
        Err(AuthError::AlreadyInitialized) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Atomically create the initial admin user if and only if no users exist yet.
///
/// Subsequent calls fail with `AuthError::AlreadyInitialized`.
pub fn setup_first_admin(
    store: &Store,
    username: &str,
    password: &str,
) -> Result<UserRecord, AuthError> {
    let (display_name, lookup_key) = normalize_username(username)?;
    if has_any_user(store)? {
        return Err(AuthError::AlreadyInitialized);
    }

    // Perform Argon2id hashing outside the write lock to avoid blocking DB writers.
    let password_hash = hash_password(password)?;

    let _guard = lock_write(store)?;
    if has_any_user_unlocked(store)? {
        return Err(AuthError::AlreadyInitialized);
    }

    let now = Utc::now().timestamp();
    let mut batch = store.database().batch();
    let id = store.alloc_id_in_batch(&mut batch, USER_SEQ_KEY)?;
    let user = UserRecord {
        id,
        username: display_name,
        password_hash,
        role: "admin".to_string(),
        created_at: now,
        updated_at: now,
    };

    let parts = store.keyspaces();
    batch.insert(&parts.users, encode_u64(id), serde_json::to_vec(&user)?);
    batch.insert(&parts.username_to_id, lookup_key.as_bytes(), encode_u64(id));
    batch.commit()?;

    Ok(user)
}

/// Authenticate a user by username and password.
///
/// Runs a dummy Argon2id verification when the username is unknown to reduce
/// username enumeration via response timing.
pub fn authenticate_user(
    store: &Store,
    username: &str,
    password: &str,
) -> Result<Option<UserRecord>, AuthError> {
    let lookup_key = username.trim().to_lowercase();
    if lookup_key.is_empty() {
        verify_dummy_password(password);
        return Ok(None);
    }

    let parts = store.keyspaces();
    let Some(id_bytes) = parts.username_to_id.get(lookup_key.as_bytes())? else {
        verify_dummy_password(password);
        return Ok(None);
    };
    let user_id = decode_u64(&id_bytes).ok_or_else(|| {
        DbError::InvalidRecord(format!("invalid user id bytes for username {lookup_key:?}"))
    })?;

    let Some(user) = load_user(store, user_id)? else {
        verify_dummy_password(password);
        return Ok(None);
    };

    if verify_password(password, &user.password_hash) {
        Ok(Some(user))
    } else {
        Ok(None)
    }
}

/// Verify the user's current password, replace it with a new Argon2id hash, and
/// revoke all active sessions belonging to that user.
pub fn change_password(
    store: &Store,
    user_id: u64,
    current_password: &str,
    new_password: &str,
) -> Result<(), AuthError> {
    let existing = load_user(store, user_id)?.ok_or(AuthError::UserNotFound)?;
    if !verify_password(current_password, &existing.password_hash) {
        return Err(AuthError::InvalidCredentials);
    }

    let new_hash = hash_password(new_password)?;

    let _guard = lock_write(store)?;
    let mut user = load_user(store, user_id)?.ok_or(AuthError::UserNotFound)?;
    user.password_hash = new_hash;
    user.updated_at = Utc::now().timestamp();

    let parts = store.keyspaces();
    let mut revoke_keys = Vec::new();
    for guard in parts.sessions.iter() {
        let (key, val) = guard.into_inner()?;
        let session: SessionRecord = serde_json::from_slice(&val)?;
        if session.user_id == user_id {
            revoke_keys.push(key.to_vec());
        }
    }

    let mut batch = store.database().batch();
    batch.insert(
        &parts.users,
        encode_u64(user_id),
        serde_json::to_vec(&user)?,
    );
    for key in revoke_keys {
        batch.remove(&parts.sessions, key);
    }
    batch.commit()?;

    Ok(())
}

/// Create a new persisted session storing only the SHA-256 digest of the raw token.
///
/// Returns `(raw_cookie_token, session_record)`.
pub fn create_session(
    store: &Store,
    user_id: u64,
    ip_addr: Option<String>,
    user_agent: Option<String>,
) -> Result<(String, SessionRecord), AuthError> {
    let raw_token = random_token_b64();
    let token_hash = sha256_hex(&raw_token);
    let csrf_token = random_token_b64();
    let now = Utc::now().timestamp();

    let record = SessionRecord {
        token_hash: token_hash.clone(),
        user_id,
        csrf_token,
        expires_at: now + SESSION_TTL_SECS,
        created_at: now,
        last_seen_at: now,
        ip_addr,
        user_agent,
    };

    let _guard = lock_write(store)?;
    store
        .keyspaces()
        .sessions
        .insert(token_hash.as_bytes(), serde_json::to_vec(&record)?)?;

    Ok((raw_token, record))
}

/// Validate a raw session token, deleting it if expired or orphaned.
pub fn validate_session(
    store: &Store,
    raw_token: &str,
) -> Result<Option<(SessionRecord, UserRecord)>, AuthError> {
    if raw_token.is_empty() {
        return Ok(None);
    }

    let token_hash = sha256_hex(raw_token);
    let parts = store.keyspaces();
    let Some(raw_session) = parts.sessions.get(token_hash.as_bytes())? else {
        return Ok(None);
    };
    let mut session: SessionRecord = serde_json::from_slice(&raw_session)?;

    if !bool::from(session.token_hash.as_bytes().ct_eq(token_hash.as_bytes())) {
        return Ok(None);
    }

    let now = Utc::now().timestamp();
    if session.expires_at <= now {
        let _guard = lock_write(store)?;
        parts.sessions.remove(token_hash.as_bytes())?;
        return Ok(None);
    }

    let Some(user) = load_user(store, session.user_id)? else {
        let _guard = lock_write(store)?;
        parts.sessions.remove(token_hash.as_bytes())?;
        return Ok(None);
    };

    if now.saturating_sub(session.last_seen_at) >= LAST_SEEN_THROTTLE_SECS {
        let _guard = lock_write(store)?;
        if let Some(current_raw) = parts.sessions.get(token_hash.as_bytes())? {
            let mut current: SessionRecord = serde_json::from_slice(&current_raw)?;
            if current.expires_at > now {
                current.last_seen_at = now;
                parts
                    .sessions
                    .insert(token_hash.as_bytes(), serde_json::to_vec(&current)?)?;
                session = current;
            } else {
                parts.sessions.remove(token_hash.as_bytes())?;
                return Ok(None);
            }
        } else {
            return Ok(None);
        }
    }

    Ok(Some((session, user)))
}

/// Delete the session identified by `raw_token`, if present.
pub fn delete_session(store: &Store, raw_token: &str) -> Result<(), AuthError> {
    if raw_token.is_empty() {
        return Ok(());
    }
    let token_hash = sha256_hex(raw_token);
    let _guard = lock_write(store)?;
    store.keyspaces().sessions.remove(token_hash.as_bytes())?;
    Ok(())
}

/// Compare a provided CSRF token against the session token in constant time.
pub fn verify_csrf(session: &SessionRecord, provided: &str) -> bool {
    if session.csrf_token.is_empty() || provided.is_empty() {
        return false;
    }
    session
        .csrf_token
        .as_bytes()
        .ct_eq(provided.as_bytes())
        .into()
}

/// Remove all expired sessions from the store and return how many were purged.
pub fn purge_expired_sessions(store: &Store) -> Result<usize, AuthError> {
    let now = Utc::now().timestamp();
    let _guard = lock_write(store)?;
    let parts = store.keyspaces();

    let mut expired_keys = Vec::new();
    for guard in parts.sessions.iter() {
        let (key, val) = guard.into_inner()?;
        let session: SessionRecord = serde_json::from_slice(&val)?;
        if session.expires_at <= now {
            expired_keys.push(key.to_vec());
        }
    }

    if expired_keys.is_empty() {
        return Ok(0);
    }

    let count = expired_keys.len();
    let mut batch = store.database().batch();
    for key in expired_keys {
        batch.remove(&parts.sessions, key);
    }
    batch.commit()?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::PathBuf;

    use super::*;

    fn test_config(admin_user: Option<&str>, admin_password: Option<&str>) -> Config {
        Config {
            data_dir: PathBuf::from("./data"),
            db_dir: PathBuf::from("./data/db"),
            index_dir: PathBuf::from("./data/index"),
            sites_dir: PathBuf::from("./data/sites"),
            backup_dir: PathBuf::from("./data/backups"),
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 4000),
            dht_port: 0,
            dht_bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            admin_user: admin_user.map(str::to_string),
            admin_password: admin_password.map(str::to_string),
            trusted_proxies: Vec::new(),
            cookie_secure: false,
        }
    }

    #[test]
    fn first_admin_setup_is_atomic_and_locks_out_second_call() {
        let (store, _dir) = Store::open_temp().expect("temp store");
        assert!(!has_any_user(&store).expect("has_any_user"));

        let admin = setup_first_admin(&store, "Admin", "super-secret-pw").expect("first setup");
        assert_eq!(admin.id, 1);
        assert_eq!(admin.username, "Admin");
        assert_eq!(admin.role, "admin");
        assert!(has_any_user(&store).expect("has_any_user after setup"));

        let err = setup_first_admin(&store, "attacker", "another-secret-pw")
            .expect_err("second setup must fail");
        assert!(matches!(err, AuthError::AlreadyInitialized));

        assert!(authenticate_user(&store, "admin", "super-secret-pw")
            .expect("auth ok")
            .is_some());
        assert!(authenticate_user(&store, "admin", "wrong-password")
            .expect("auth wrong pw")
            .is_none());
        assert!(authenticate_user(&store, "unknown", "super-secret-pw")
            .expect("auth unknown")
            .is_none());
    }

    #[test]
    fn bootstrap_admin_from_env_creates_once_and_is_idempotent() {
        let (store, _dir) = Store::open_temp().expect("temp store");
        let empty_cfg = test_config(None, None);
        assert!(!bootstrap_admin_from_env(&store, &empty_cfg).expect("no env vars"));
        assert!(!has_any_user(&store).expect("still empty"));

        let cfg = test_config(Some("root"), Some("strong-bootstrap-pw"));
        assert!(bootstrap_admin_from_env(&store, &cfg).expect("first bootstrap"));
        assert!(!bootstrap_admin_from_env(&store, &cfg).expect("second bootstrap is no-op"));

        let user = authenticate_user(&store, "root", "strong-bootstrap-pw")
            .expect("authenticate bootstrapped admin")
            .expect("should succeed");
        assert_eq!(user.role, "admin");
    }

    #[test]
    fn session_lifecycle_expiry_csrf_and_purge() {
        let (store, _dir) = Store::open_temp().expect("temp store");
        let admin = setup_first_admin(&store, "admin", "initial-password").expect("setup admin");

        let (raw_token, created) = create_session(
            &store,
            admin.id,
            Some("203.0.113.5".to_string()),
            Some("test-agent".to_string()),
        )
        .expect("create session");
        assert_ne!(raw_token, created.token_hash);
        assert_eq!(created.token_hash, sha256_hex(&raw_token));
        assert!(store
            .keyspaces()
            .sessions
            .get(raw_token.as_bytes())
            .expect("raw lookup")
            .is_none());

        let (session, user) = validate_session(&store, &raw_token)
            .expect("validate session")
            .expect("session should be valid");
        assert_eq!(user.id, admin.id);
        assert!(verify_csrf(&session, &session.csrf_token));
        assert!(!verify_csrf(&session, "wrong-csrf"));
        assert!(!verify_csrf(&session, ""));

        // Expire session and confirm validation rejects and deletes it.
        let mut expired = session.clone();
        expired.expires_at = Utc::now().timestamp() - 1;
        store
            .keyspaces()
            .sessions
            .insert(
                expired.token_hash.as_bytes(),
                serde_json::to_vec(&expired).expect("encode expired"),
            )
            .expect("write expired");
        assert!(validate_session(&store, &raw_token)
            .expect("validate expired")
            .is_none());
        assert!(store
            .keyspaces()
            .sessions
            .get(expired.token_hash.as_bytes())
            .expect("lookup after expiry")
            .is_none());

        // Create two sessions, expire one, purge expired.
        let (tok_active, _) = create_session(&store, admin.id, None, None).expect("active session");
        let (tok_old, mut rec_old) =
            create_session(&store, admin.id, None, None).expect("old session");
        rec_old.expires_at = Utc::now().timestamp() - 10;
        store
            .keyspaces()
            .sessions
            .insert(
                rec_old.token_hash.as_bytes(),
                serde_json::to_vec(&rec_old).expect("encode old"),
            )
            .expect("write old");

        assert_eq!(purge_expired_sessions(&store).expect("purge"), 1);
        assert!(validate_session(&store, &tok_old)
            .expect("check old")
            .is_none());
        assert!(validate_session(&store, &tok_active)
            .expect("check active")
            .is_some());

        delete_session(&store, &tok_active).expect("logout");
        assert!(validate_session(&store, &tok_active)
            .expect("check deleted")
            .is_none());
    }

    #[test]
    fn change_password_verifies_current_and_revokes_sessions() {
        let (store, _dir) = Store::open_temp().expect("temp store");
        let admin = setup_first_admin(&store, "admin", "old-password-123").expect("setup");
        let (tok1, _) = create_session(&store, admin.id, None, None).expect("sess 1");
        let (tok2, _) = create_session(&store, admin.id, None, None).expect("sess 2");

        let err = change_password(&store, admin.id, "wrong-current", "new-password-456")
            .expect_err("wrong current password must fail");
        assert!(matches!(err, AuthError::InvalidCredentials));

        change_password(&store, admin.id, "old-password-123", "new-password-456")
            .expect("change password should succeed");

        assert!(authenticate_user(&store, "admin", "old-password-123")
            .expect("old pw")
            .is_none());
        assert!(authenticate_user(&store, "admin", "new-password-456")
            .expect("new pw")
            .is_some());
        assert!(validate_session(&store, &tok1).expect("sess 1").is_none());
        assert!(validate_session(&store, &tok2).expect("sess 2").is_none());
    }
}
