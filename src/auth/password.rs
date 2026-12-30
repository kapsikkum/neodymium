use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};

use super::AuthError;

/// Minimum allowed password length in Unicode scalar values.
pub const MIN_PASSWORD_LEN: usize = 8;
/// Maximum allowed password length in Unicode scalar values.
pub const MAX_PASSWORD_LEN: usize = 128;

// Precomputed Argon2id PHC string (m=19456, t=2, p=1) for constant-work dummy verification.
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

/// Validate password length and hash with Argon2id (`m=19456 KiB, t=2, p=1`).
pub fn hash_password(password: &str) -> Result<String, AuthError> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(AuthError::InvalidPassword(format!(
            "must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    if len > MAX_PASSWORD_LEN {
        return Err(AuthError::InvalidPassword(format!(
            "must be at most {MAX_PASSWORD_LEN} characters"
        )));
    }

    let params =
        Params::new(19_456, 2, 1, None).map_err(|err| AuthError::PasswordHash(err.to_string()))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let salt = SaltString::generate(&mut OsRng);

    argon2
        .hash_password(password.as_bytes(), &salt)
        .map(|ph| ph.to_string())
        .map_err(|err| AuthError::PasswordHash(err.to_string()))
}

/// Verify a plaintext password against a PHC-formatted Argon2 hash in constant time.
pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub(crate) fn verify_dummy_password(password: &str) {
    let _ = verify_password(password, DUMMY_PASSWORD_HASH);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_verifies_password_with_argon2id_params() {
        let hash = hash_password("correct horse battery staple").expect("hash should succeed");
        assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("wrong password", &hash));
        assert!(!verify_password(
            "correct horse battery staple",
            "not-a-phc-hash"
        ));
    }

    #[test]
    fn rejects_short_and_overlong_passwords() {
        assert!(matches!(
            hash_password("short"),
            Err(AuthError::InvalidPassword(_))
        ));
        assert!(matches!(
            hash_password("1234567"),
            Err(AuthError::InvalidPassword(_))
        ));
        let exact_min = "12345678";
        assert!(hash_password(exact_min).is_ok());

        let too_long = "a".repeat(MAX_PASSWORD_LEN + 1);
        assert!(matches!(
            hash_password(&too_long),
            Err(AuthError::InvalidPassword(_))
        ));
    }

    #[test]
    fn dummy_hash_parses_and_never_matches() {
        let parsed = PasswordHash::new(DUMMY_PASSWORD_HASH).expect("dummy hash must be valid PHC");
        assert_eq!(parsed.algorithm.as_str(), "argon2id");
        assert!(!verify_password("anything", DUMMY_PASSWORD_HASH));
    }
}
