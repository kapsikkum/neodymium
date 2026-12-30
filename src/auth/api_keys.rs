use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use chrono::Utc;
use subtle::ConstantTimeEq;

use crate::db::{decode_u64, encode_u64, ApiKeyRecord, DbError, Store};

use super::{lock_write, random_token_b64, sha256_hex, AuthError};

const API_KEY_SEQ_KEY: &str = "api_keys_seq";
const API_KEY_PREFIX: &str = "nd_";
const API_KEY_DISPLAY_PREFIX_LEN: usize = 11;
const MAX_KEY_NAME_LEN: usize = 128;
const LAST_USED_THROTTLE_SECS: i64 = 60;

/// Permission scope granted to an API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ApiScope {
    Torznab,
    JsonRead,
    Admin,
}

impl ApiScope {
    /// Canonical lowercase scope name persisted in storage.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Torznab => "torznab",
            Self::JsonRead => "json_read",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for ApiScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ApiScope {
    type Err = AuthError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "torznab" => Ok(Self::Torznab),
            "json_read" => Ok(Self::JsonRead),
            "admin" => Ok(Self::Admin),
            other => Err(AuthError::InvalidScope(other.to_string())),
        }
    }
}

/// Format a slice of scopes as a sorted, deduplicated comma-separated string.
pub fn format_scopes(scopes: &[ApiScope]) -> String {
    let unique: BTreeSet<ApiScope> = scopes.iter().copied().collect();
    unique
        .into_iter()
        .map(ApiScope::as_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// Parse a comma-separated scope string, ignoring empty or unknown entries.
pub fn parse_scopes(raw: &str) -> Vec<ApiScope> {
    raw.split(',')
        .filter_map(|part| ApiScope::from_str(part).ok())
        .collect()
}

/// Newly created API key containing the one-time plaintext key value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedApiKey {
    pub record: ApiKeyRecord,
    pub raw_key: String,
}

/// Create and persist a scoped API key, returning the raw `nd_...` key once.
pub fn create_api_key(
    store: &Store,
    name: &str,
    scopes: &[ApiScope],
) -> Result<CreatedApiKey, AuthError> {
    let trimmed_name = name.trim();
    if trimmed_name.is_empty() {
        return Err(AuthError::InvalidInput(
            "api key name must not be empty".to_string(),
        ));
    }
    if trimmed_name.chars().count() > MAX_KEY_NAME_LEN {
        return Err(AuthError::InvalidInput(format!(
            "api key name must be at most {MAX_KEY_NAME_LEN} characters"
        )));
    }
    if scopes.is_empty() {
        return Err(AuthError::InvalidInput(
            "api key must include at least one scope".to_string(),
        ));
    }

    let raw_key = format!("{API_KEY_PREFIX}{}", random_token_b64());
    let key_prefix: String = raw_key.chars().take(API_KEY_DISPLAY_PREFIX_LEN).collect();
    let key_hash = sha256_hex(&raw_key);
    let scope_str = format_scopes(scopes);
    let now = Utc::now().timestamp();

    let _guard = lock_write(store)?;
    let mut batch = store.database().batch();
    let id = store.alloc_id_in_batch(&mut batch, API_KEY_SEQ_KEY)?;
    let record = ApiKeyRecord {
        id,
        name: trimmed_name.to_string(),
        key_prefix,
        key_hash: key_hash.clone(),
        scopes: scope_str,
        revoked_at: None,
        last_used_at: None,
        created_at: now,
    };

    let parts = store.keyspaces();
    batch.insert(
        &parts.api_keys,
        encode_u64(id),
        serde_json::to_vec(&record)?,
    );
    batch.insert(
        &parts.api_key_hash_to_id,
        key_hash.as_bytes(),
        encode_u64(id),
    );
    batch.commit()?;

    Ok(CreatedApiKey { record, raw_key })
}

/// List all API key metadata records ordered by ascending ID (never exposes raw keys).
pub fn list_api_keys(store: &Store) -> Result<Vec<ApiKeyRecord>, AuthError> {
    let mut keys = Vec::new();
    for guard in store.keyspaces().api_keys.iter() {
        let val = guard.value()?;
        keys.push(serde_json::from_slice(&val)?);
    }
    Ok(keys)
}

/// Revoke an API key by ID. Returns `true` if the key existed.
pub fn revoke_api_key(store: &Store, id: u64) -> Result<bool, AuthError> {
    let _guard = lock_write(store)?;
    let parts = store.keyspaces();
    let id_key = encode_u64(id);
    let Some(raw) = parts.api_keys.get(id_key)? else {
        return Ok(false);
    };
    let mut record: ApiKeyRecord = serde_json::from_slice(&raw)?;
    if record.revoked_at.is_none() {
        record.revoked_at = Some(Utc::now().timestamp());
        parts
            .api_keys
            .insert(id_key, serde_json::to_vec(&record)?)?;
    }
    Ok(true)
}

/// Verify a raw API key, ensuring it is unrevoked and grants `required_scope` (or `Admin`).
///
/// Updates `last_used_at` at most once per 60 seconds to avoid write amplification.
pub fn verify_api_key(
    store: &Store,
    raw_key: &str,
    required_scope: ApiScope,
) -> Result<Option<ApiKeyRecord>, AuthError> {
    if !raw_key.starts_with(API_KEY_PREFIX) || raw_key.len() <= API_KEY_DISPLAY_PREFIX_LEN {
        return Ok(None);
    }

    let provided_hash = sha256_hex(raw_key);
    let parts = store.keyspaces();
    let Some(id_bytes) = parts.api_key_hash_to_id.get(provided_hash.as_bytes())? else {
        return Ok(None);
    };
    let id = decode_u64(&id_bytes).ok_or_else(|| {
        DbError::InvalidRecord("invalid api key id bytes in hash index".to_string())
    })?;
    let id_key = encode_u64(id);

    let Some(raw_record) = parts.api_keys.get(id_key)? else {
        return Ok(None);
    };
    let mut record: ApiKeyRecord = serde_json::from_slice(&raw_record)?;

    if !bool::from(record.key_hash.as_bytes().ct_eq(provided_hash.as_bytes())) {
        return Ok(None);
    }
    if record.revoked_at.is_some() {
        return Ok(None);
    }

    let granted = parse_scopes(&record.scopes);
    if !granted.contains(&ApiScope::Admin) && !granted.contains(&required_scope) {
        return Ok(None);
    }

    let now = Utc::now().timestamp();
    let should_update = record
        .last_used_at
        .is_none_or(|ts| now.saturating_sub(ts) >= LAST_USED_THROTTLE_SECS);
    if should_update {
        let _guard = lock_write(store)?;
        if let Some(latest_raw) = parts.api_keys.get(id_key)? {
            let mut latest: ApiKeyRecord = serde_json::from_slice(&latest_raw)?;
            if latest.revoked_at.is_some() {
                return Ok(None);
            }
            latest.last_used_at = Some(now);
            parts
                .api_keys
                .insert(id_key, serde_json::to_vec(&latest)?)?;
            record = latest;
        } else {
            return Ok(None);
        }
    }

    Ok(Some(record))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_parsing_and_formatting_roundtrip() {
        let formatted = format_scopes(&[ApiScope::JsonRead, ApiScope::Torznab, ApiScope::Torznab]);
        assert_eq!(formatted, "torznab,json_read");
        assert_eq!(
            parse_scopes(" Torznab , JSON_READ , unknown , "),
            vec![ApiScope::Torznab, ApiScope::JsonRead]
        );
        assert!(ApiScope::from_str("bogus").is_err());
    }

    #[test]
    fn creates_enforces_scopes_revokes_and_rejects_invalid_keys() {
        let (store, _dir) = Store::open_temp().expect("temp store");

        let torznab_key =
            create_api_key(&store, "Sonarr", &[ApiScope::Torznab]).expect("create torznab key");
        assert!(torznab_key.raw_key.starts_with("nd_"));
        assert_eq!(torznab_key.record.key_prefix.len(), 11);
        assert_eq!(torznab_key.record.key_prefix, &torznab_key.raw_key[..11]);
        assert_eq!(
            torznab_key.record.key_hash,
            sha256_hex(&torznab_key.raw_key)
        );

        let admin_key =
            create_api_key(&store, "CLI", &[ApiScope::Admin]).expect("create admin key");

        // Torznab key works for Torznab, fails for JsonRead and Admin.
        let verified = verify_api_key(&store, &torznab_key.raw_key, ApiScope::Torznab)
            .expect("verify torznab")
            .expect("should allow torznab");
        assert!(verified.last_used_at.is_some());
        assert!(
            verify_api_key(&store, &torznab_key.raw_key, ApiScope::JsonRead)
                .expect("verify json_read")
                .is_none()
        );
        assert!(
            verify_api_key(&store, &torznab_key.raw_key, ApiScope::Admin)
                .expect("verify admin")
                .is_none()
        );

        // Admin key satisfies any scope.
        assert!(
            verify_api_key(&store, &admin_key.raw_key, ApiScope::Torznab)
                .expect("admin torznab")
                .is_some()
        );
        assert!(
            verify_api_key(&store, &admin_key.raw_key, ApiScope::JsonRead)
                .expect("admin json_read")
                .is_some()
        );
        assert!(verify_api_key(&store, &admin_key.raw_key, ApiScope::Admin)
            .expect("admin admin")
            .is_some());

        // Invalid keys rejected.
        assert!(verify_api_key(&store, "invalid", ApiScope::Torznab)
            .expect("invalid format")
            .is_none());
        assert!(
            verify_api_key(&store, "nd_doesnotexist123456", ApiScope::Torznab)
                .expect("unknown key")
                .is_none()
        );

        // Listing returns metadata without raw keys.
        let listed = list_api_keys(&store).expect("list keys");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].key_prefix, torznab_key.record.key_prefix);
        assert_eq!(listed[1].key_prefix, admin_key.record.key_prefix);

        // Revocation takes effect immediately.
        assert!(revoke_api_key(&store, torznab_key.record.id).expect("revoke existing"));
        assert!(!revoke_api_key(&store, 9999).expect("revoke missing"));
        assert!(
            verify_api_key(&store, &torznab_key.raw_key, ApiScope::Torznab)
                .expect("verify revoked")
                .is_none()
        );
    }
}
