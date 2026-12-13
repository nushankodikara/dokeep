//! Authentication helpers using Argon2id and HttpOnly session cookies.

use anyhow::{anyhow, Result};
use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::http::HeaderMap;

/// Cookie name used to store the active session token.
pub const SESSION_COOKIE_NAME: &str = "dokeep_session";

/// Hashes a plaintext password with Argon2id and a random salt.
pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    let hash = argon2
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("Password hashing failed: {e}"))?;
    Ok(hash.to_string())
}

/// Verifies a plaintext password against a stored Argon2id PHC hash.
pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(stored_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Extracts the Dokeep session token from the HTTP `Cookie` header.
pub fn extract_session_token(headers: &HeaderMap) -> Option<String> {
    let cookie_header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for part in cookie_header.split(';') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Builds a `Set-Cookie` header value for a session token.
pub fn build_session_cookie(token: &str, max_age_seconds: i64) -> String {
    format!(
        "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_seconds}"
    )
}

/// Builds a `Set-Cookie` header value that clears the session cookie.
pub fn clear_session_cookie() -> String {
    format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// Generates a new random Base32 TOTP secret.
pub fn generate_totp_secret() -> String {
    totp_rs::Secret::generate_secret().to_encoded().to_string()
}

/// Generates a base64-encoded PNG QR code for a TOTP secret and username.
pub fn totp_qr_base64(username: &str, base32_secret: &str) -> Result<String> {
    let secret = totp_rs::Secret::Encoded(base32_secret.to_string())
        .to_bytes()
        .map_err(|e| anyhow!("Invalid TOTP secret: {e}"))?;
    let totp = totp_rs::TOTP::new(
        totp_rs::Algorithm::SHA1,
        6,
        1,
        30,
        secret,
        Some("Dokeep".to_string()),
        username.to_string(),
    )
    .map_err(|e| anyhow!("TOTP build failed: {e}"))?;
    totp.get_qr_base64()
        .map_err(|e| anyhow!("QR generation failed: {e}"))
}

/// Verifies a 6-digit TOTP code against a Base32 secret.
pub fn verify_totp_code(base32_secret: &str, code: &str) -> bool {
    let Ok(secret) = totp_rs::Secret::Encoded(base32_secret.to_string()).to_bytes() else {
        return false;
    };
    let Ok(totp) = totp_rs::TOTP::new(
        totp_rs::Algorithm::SHA1,
        6,
        1,
        30,
        secret,
        Some("Dokeep".to_string()),
        "dokeep".to_string(),
    ) else {
        return false;
    };
    totp.check_current(code.trim()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_roundtrip() {
        let hash = hash_password("correct-horse-battery-staple").unwrap();
        assert!(verify_password("correct-horse-battery-staple", &hash));
        assert!(!verify_password("wrong-password", &hash));
    }
}
