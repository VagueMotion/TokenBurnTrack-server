use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use sha2::{Digest, Sha256};

pub const MIN_PASSWORD_CHARS: usize = 8;
pub const MAX_PASSWORD_BYTES: usize = 1024;
pub const DEFAULT_SETUP_CODE: &str = "setup-TBT";
const MIN_SETUP_CODE_CHARS: usize = 8;
const MAX_FAILURES: u32 = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    let hash: PasswordHash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow::anyhow!("cannot hash the password: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    Argon2::default()
        .verify_password(password.as_bytes(), hash)
        .is_ok()
}

fn random_hex(bytes: usize) -> anyhow::Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("no system randomness: {e}"))?;
    Ok(hex(&buf))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn new_token() -> anyhow::Result<String> {
    Ok(format!("tbts_{}", random_hex(32)?))
}

pub fn parse_setup_code(value: &str) -> anyhow::Result<&str> {
    let code = value.trim();
    if code.is_empty() {
        return Ok(DEFAULT_SETUP_CODE);
    }
    if code.chars().count() < MIN_SETUP_CODE_CHARS {
        anyhow::bail!("SETUP_CODE needs at least {MIN_SETUP_CODE_CHARS} characters");
    }
    Ok(code)
}

pub fn new_server_id() -> anyhow::Result<String> {
    random_hex(16)
}

/// Tokens are random, so a plain hash is enough to store them.
pub fn hash_secret(secret: &str) -> String {
    hex(&Sha256::digest(secret.as_bytes()))
}

/// Limits password and setup code guesses across all clients. Behind a reverse proxy
/// every client has the same address, so counting per address would not help.
#[derive(Default)]
pub struct AttemptLimit(Mutex<Option<(Instant, u32)>>);

impl AttemptLimit {
    /// Counts the attempt before it is checked, so parallel guesses cannot slip through.
    /// Returns how long to wait once there were too many.
    pub fn begin(&self) -> Result<(), Duration> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let (start, count) = state
            .filter(|(start, _)| now.duration_since(*start) < FAILURE_WINDOW)
            .unwrap_or((now, 0));
        if count >= MAX_FAILURES {
            return Err(FAILURE_WINDOW - now.duration_since(start));
        }
        *state = Some((start, count + 1));
        Ok(())
    }

    /// Takes back one counted attempt. It does not clear the others, or a signed-in
    /// device logging in regularly would keep resetting an attacker's count.
    pub fn succeeded(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, count)) = state.as_mut() {
            *count = count.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_roundtrip() {
        let hash = hash_password("correct horse").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse", &hash));
        assert!(!verify_password("wrong horse", &hash));
        assert!(!verify_password("correct horse", "not a hash"));
    }

    #[test]
    fn setup_code_is_trimmed_long_enough_and_has_a_default() {
        for unset in ["", "   ", "\t\n"] {
            assert_eq!(parse_setup_code(unset).unwrap(), "setup-TBT");
        }
        assert_eq!(parse_setup_code(" 12345678\n").unwrap(), "12345678");
        let err = parse_setup_code(" secret7 ").unwrap_err().to_string();
        assert!(err.contains("SETUP_CODE"), "{err}");
        assert!(!err.contains("secret7"), "{err}");
    }

    #[test]
    fn limit_blocks_after_failures_but_not_successes() {
        let limit = AttemptLimit::default();
        for _ in 0..50 {
            limit.begin().unwrap();
            limit.succeeded();
        }
        for _ in 0..MAX_FAILURES {
            limit.begin().unwrap();
        }
        assert!(limit.begin().unwrap_err() <= FAILURE_WINDOW);
    }
}
