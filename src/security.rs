//! 密码散列（argon2id）、AES-256-GCM 密封、会话令牌与登录限流。

use crate::error::AppError;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::Engine as _;
use rand::RngCore;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub fn hash_password(password: &str) -> Result<String, AppError> {
    let salt = SaltString::generate(&mut rand::rngs::OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| AppError::internal(format!("argon2 hash failed: {e}")))
}

pub fn verify_password(stored: &str, password: &str) -> bool {
    let parsed = match PasswordHash::new(stored) {
        Ok(hash) => hash,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn constant_time_equal(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 密码策略：至少 8 个字符，且大写/小写/数字/符号四类中至少满足三类。
pub fn validate_password(password: &str) -> Result<(), AppError> {
    if password.chars().count() < 8 {
        return Err(AppError::validation(
            "password must be at least 8 characters",
        ));
    }
    let mut categories = 0;
    if password.chars().any(|c| c.is_ascii_uppercase()) {
        categories += 1;
    }
    if password.chars().any(|c| c.is_ascii_lowercase()) {
        categories += 1;
    }
    if password.chars().any(|c| c.is_ascii_digit()) {
        categories += 1;
    }
    if password.chars().any(|c| !c.is_ascii_alphanumeric()) {
        categories += 1;
    }
    if categories < 3 {
        return Err(AppError::validation(
            "password must contain at least 3 of: uppercase, lowercase, digit, symbol",
        ));
    }
    Ok(())
}

/// SSH 私钥/口令的 AES-256-GCM 密封，主密钥来自 KSHOP_MASTER_KEY 或 dataDir/master.key。
pub struct SecretBox {
    cipher: Aes256Gcm,
}

impl SecretBox {
    pub fn new(data_dir: &Path) -> Result<Self, AppError> {
        let key_bytes = match std::env::var("KSHOP_MASTER_KEY") {
            Ok(encoded) => base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .map_err(|e| AppError::internal(format!("invalid KSHOP_MASTER_KEY: {e}")))?,
            Err(_) => {
                let key_file = data_dir.join("master.key");
                if key_file.exists() {
                    let encoded = std::fs::read_to_string(&key_file)?;
                    base64::engine::general_purpose::STANDARD
                        .decode(encoded.trim())
                        .map_err(|e| AppError::internal(format!("invalid master.key: {e}")))?
                } else {
                    let mut bytes = [0u8; 32];
                    rand::rngs::OsRng.fill_bytes(&mut bytes);
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                    std::fs::write(&key_file, encoded)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            &key_file,
                            std::fs::Permissions::from_mode(0o600),
                        );
                    }
                    bytes.to_vec()
                }
            }
        };
        if key_bytes.len() != 32 {
            return Err(AppError::internal("master key must be 32 bytes"));
        }
        Ok(Self {
            cipher: Aes256Gcm::new_from_slice(&key_bytes)
                .map_err(|e| AppError::internal(format!("cipher init failed: {e}")))?,
        })
    }

    pub fn encrypt(&self, plain: &str) -> Result<String, AppError> {
        let mut nonce_bytes = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(nonce, plain.as_bytes())
            .map_err(|e| AppError::internal(format!("encrypt failed: {e}")))?;
        Ok(format!(
            "{}.{}.{}",
            base64::engine::general_purpose::STANDARD.encode(nonce_bytes),
            base64::engine::general_purpose::STANDARD
                .encode(&ciphertext[..16.min(ciphertext.len())]),
            base64::engine::general_purpose::STANDARD
                .encode(&ciphertext[16.min(ciphertext.len())..])
        ))
    }

    pub fn decrypt(&self, value: &str) -> Result<String, AppError> {
        let parts: Vec<&str> = value.split('.').collect();
        if parts.len() != 3 {
            return Err(AppError::internal("invalid secret encoding"));
        }
        let nonce_bytes = base64::engine::general_purpose::STANDARD
            .decode(parts[0])
            .map_err(|e| AppError::internal(format!("invalid secret nonce: {e}")))?;
        let head = base64::engine::general_purpose::STANDARD
            .decode(parts[1])
            .map_err(|_e| AppError::internal("invalid secret tag"))?;
        let tail = base64::engine::general_purpose::STANDARD
            .decode(parts[2])
            .map_err(|_e| AppError::internal("invalid secret body"))?;
        let mut ciphertext = head;
        ciphertext.extend_from_slice(&tail);
        let plaintext = self
            .cipher
            .decrypt(Nonce::from_slice(&nonce_bytes), ciphertext.as_slice())
            .map_err(|_| AppError::internal("secret authentication failed"))?;
        String::from_utf8(plaintext).map_err(|_| AppError::internal("secret is not utf-8"))
    }
}

pub struct RateLimiter {
    limit: usize,
    window: Duration,
    buckets: Mutex<HashMap<String, Vec<Instant>>>,
}

impl RateLimiter {
    pub fn from_spec(spec: &str) -> Self {
        let mut parts = spec.split('/');
        let limit: usize = parts.next().and_then(|v| v.parse().ok()).unwrap_or(10);
        let window = match (parts.next(), parts.next()) {
            (Some(n), Some("s")) => Duration::from_secs(n.parse().unwrap_or(5)),
            (Some(n), Some("m")) => Duration::from_secs(n.parse().unwrap_or(5) * 60),
            (Some(n), Some("h")) => Duration::from_secs(n.parse().unwrap_or(1) * 3600),
            _ => Duration::from_secs(300),
        };
        Self {
            limit,
            window,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, key: &str) -> bool {
        let mut buckets = self.buckets.lock().unwrap();
        let now = Instant::now();
        let events = buckets.entry(key.to_string()).or_default();
        events.retain(|ts| now.duration_since(*ts) < self.window);
        if events.len() >= self.limit {
            return false;
        }
        events.push(now);
        true
    }

    pub fn remaining(&self, key: &str) -> usize {
        let buckets = self.buckets.lock().unwrap();
        let now = Instant::now();
        buckets
            .get(key)
            .map(|events| {
                let active = events
                    .iter()
                    .filter(|ts| now.duration_since(**ts) < self.window)
                    .count();
                self.limit.saturating_sub(active)
            })
            .unwrap_or(self.limit)
    }
}

#[cfg(test)]
mod tests {
    use super::validate_password;

    #[test]
    fn accepts_password_with_three_of_four_categories() {
        assert!(validate_password("Abcd1234").is_ok()); // 大写+小写+数字，三类
        assert!(validate_password("Abcd1234!").is_ok()); // 四类
        assert!(validate_password("abcd1234!").is_ok()); // 小写+数字+符号，三类
    }

    #[test]
    fn rejects_weak_or_short_passwords() {
        assert!(validate_password("12345678").is_err()); // 仅数字一类
        assert!(validate_password("Ab1!").is_err()); // 太短
        assert!(validate_password("abcdefgh").is_err()); // 仅小写一类
        assert!(validate_password("abcd1234").is_err()); // 仅两类
        assert!(validate_password("Ab1!Zz").is_err()); // 长度不足 8
    }
}
