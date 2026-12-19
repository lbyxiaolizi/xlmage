//! Cryptographic helpers (`ChaCha20-Poly1305` + `HKDF-SHA256`, `Argon2id`,
//! CSPRNG opaque tokens + `SHA-256 hex`, constant-time comparison, Base62 short IDs).

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{Error as PasswordHashError, PasswordHasher, PasswordVerifier};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use rand::TryRng as _;
use rand::rngs::SysRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use xlmage_shared::{ShareCode, ShortId};
use zeroize::Zeroizing;

use crate::error::CoreError;

/// Minimum required decoded master key length in bytes (256 bits).
pub const MIN_MASTER_KEY_BYTES: usize = 32;
/// ChaCha20-Poly1305 nonce size in bytes (96 bits).
pub const NONCE_LEN: usize = 12;
/// Envelope format version byte (`[magic(2) | format_ver(1) | key_ver(2 BE) | nonce(12) | ct+tag]`).
pub const ENVELOPE_VERSION: u8 = 1;

const ENVELOPE_MAGIC: &[u8; 2] = b"XM";
const HEADER_LEN: usize = 2 + 1 + 2; // magic + format_version + key_version
const POLY1305_TAG_LEN: usize = 16;
const HKDF_SALT: &[u8] = b"xlmage-master-key-hkdf-salt-v1";
const BASE62_ALPHABET: &[u8; 62] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Domain-separation context for HKDF-SHA256 subkeys derived from `master_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyContext {
    /// Encrypting `storage_strategies.config_enc`.
    StorageCreds,
    /// Signing/encrypting password-unlocked share cookies.
    ShareCookie,
    /// Signing short-lived media/transform URLs.
    MediaHmac,
}

impl KeyContext {
    pub const fn hkdf_info(self) -> &'static [u8] {
        match self {
            Self::StorageCreds => b"xlmage/v1/storage_creds",
            Self::ShareCookie => b"xlmage/v1/share_cookie",
            Self::MediaHmac => b"xlmage/v1/media_hmac",
        }
    }

    const fn aad_tag(self) -> u8 {
        match self {
            Self::StorageCreds => 1,
            Self::ShareCookie => 2,
            Self::MediaHmac => 3,
        }
    }
}

/// Versioned AEAD box using `ChaCha20-Poly1305` with `HKDF-SHA256` domain-separated subkeys.
///
/// Ciphertext wire format (self-contained for key rotation):
/// `b"XM" || format_version(u8) || key_version(u16 BE) || nonce(12B) || ciphertext || tag(16B)`.
/// Associated data binds `format_version`, `key_version`, and `KeyContext` so ciphertexts
/// cannot be replayed across contexts or have their version metadata tampered with.
#[derive(Clone)]
pub struct SecretBox {
    master_key: Zeroizing<Vec<u8>>,
    key_version: u16,
}

impl std::fmt::Debug for SecretBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretBox")
            .field("key_version", &self.key_version)
            .field("master_key", &"[REDACTED]")
            .finish()
    }
}

impl SecretBox {
    pub fn new(master_key: impl Into<Vec<u8>>, key_version: u16) -> Result<Self, CoreError> {
        let key = Zeroizing::new(master_key.into());
        if key.len() < MIN_MASTER_KEY_BYTES {
            return Err(CoreError::Crypto(format!(
                "master key must be at least {MIN_MASTER_KEY_BYTES} bytes"
            )));
        }
        Ok(Self {
            master_key: key,
            key_version,
        })
    }

    pub fn from_base64(encoded: &str, key_version: u16) -> Result<Self, CoreError> {
        let trimmed = Zeroizing::new(encoded.trim().to_string());
        let decoded = STANDARD
            .decode(trimmed.as_bytes())
            .map_err(|e| CoreError::Crypto(format!("invalid base64 master key: {e}")))?;
        Self::new(decoded, key_version)
    }

    pub const fn key_version(&self) -> u16 {
        self.key_version
    }

    /// Derives a 32-byte domain-separated subkey for `ctx` via HKDF-SHA256.
    pub fn derive_subkey(&self, ctx: KeyContext) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), &self.master_key);
        let mut okm = Zeroizing::new([0u8; 32]);
        hk.expand(ctx.hkdf_info(), &mut *okm)
            .map_err(|_| CoreError::Crypto("HKDF expand failed".to_string()))?;
        Ok(okm)
    }

    /// Extracts the key version embedded in an encrypted envelope header without decrypting.
    pub fn peek_key_version(envelope: &[u8]) -> Result<u16, CoreError> {
        if envelope.len() < HEADER_LEN + NONCE_LEN + POLY1305_TAG_LEN {
            return Err(CoreError::Crypto("ciphertext envelope too short".to_string()));
        }
        if &envelope[0..2] != ENVELOPE_MAGIC {
            return Err(CoreError::Crypto("invalid ciphertext magic header".to_string()));
        }
        if envelope[2] != ENVELOPE_VERSION {
            return Err(CoreError::Crypto(format!(
                "unsupported ciphertext envelope version: {}",
                envelope[2]
            )));
        }
        Ok(u16::from_be_bytes([envelope[3], envelope[4]]))
    }

    /// Encrypts `plaintext` under the HKDF-derived key for `ctx` with a fresh 96-bit CSPRNG nonce.
    pub fn encrypt(&self, ctx: KeyContext, plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
        let subkey = self.derive_subkey(ctx)?;
        let key = Key::from(*subkey);
        let cipher = ChaCha20Poly1305::new(&key);

        let mut nonce_bytes = [0u8; NONCE_LEN];
        fill_random_bytes(&mut nonce_bytes)?;
        let nonce = Nonce::from(nonce_bytes);

        let aad = build_aad(ENVELOPE_VERSION, self.key_version, ctx);
        let ct = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| CoreError::Crypto("AEAD encryption failed".to_string()))?;

        let mut out = Vec::with_capacity(HEADER_LEN + NONCE_LEN + ct.len());
        out.extend_from_slice(ENVELOPE_MAGIC);
        out.push(ENVELOPE_VERSION);
        out.extend_from_slice(&self.key_version.to_be_bytes());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts `envelope` under `ctx`; fails if tampered, wrong key version, or wrong context.
    pub fn decrypt(&self, ctx: KeyContext, envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, CoreError> {
        let key_version = Self::peek_key_version(envelope)?;
        if key_version != self.key_version {
            return Err(CoreError::Crypto(format!(
                "key version mismatch: envelope={key_version}, box={}",
                self.key_version
            )));
        }

        let subkey = self.derive_subkey(ctx)?;
        let key = Key::from(*subkey);
        let cipher = ChaCha20Poly1305::new(&key);

        let nonce_bytes: [u8; NONCE_LEN] = envelope[HEADER_LEN..HEADER_LEN + NONCE_LEN]
            .try_into()
            .map_err(|_| CoreError::Crypto("invalid nonce slice".to_string()))?;
        let nonce = Nonce::from(nonce_bytes);
        let ciphertext = &envelope[HEADER_LEN + NONCE_LEN..];
        let aad = build_aad(ENVELOPE_VERSION, key_version, ctx);

        let plaintext = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| CoreError::Crypto("AEAD decryption failed".to_string()))?;
        Ok(Zeroizing::new(plaintext))
    }
}

fn build_aad(format_version: u8, key_version: u16, ctx: KeyContext) -> [u8; 6] {
    let kv = key_version.to_be_bytes();
    [ENVELOPE_MAGIC[0], ENVELOPE_MAGIC[1], format_version, kv[0], kv[1], ctx.aad_tag()]
}

/// Fills `dest` using the operating system CSPRNG (`SysRng`).
pub fn fill_random_bytes(dest: &mut [u8]) -> Result<(), CoreError> {
    SysRng
        .try_fill_bytes(dest)
        .map_err(|e| CoreError::Crypto(format!("CSPRNG failure: {e}")))
}

/// Generates a fresh 256-bit master key suitable for `SecretBox` (`xlmage keygen`).
pub fn generate_master_key() -> Result<Zeroizing<[u8; 32]>, CoreError> {
    let mut key = Zeroizing::new([0u8; 32]);
    fill_random_bytes(&mut *key)?;
    Ok(key)
}

/// Generates a Base64-encoded 256-bit master key string (`xlmage keygen`).
pub fn generate_master_key_base64() -> Result<Zeroizing<String>, CoreError> {
    let key = generate_master_key()?;
    Ok(Zeroizing::new(STANDARD.encode(*key)))
}

/// Hashes a password with Argon2id (v19) using a CSPRNG salt into a PHC string.
pub fn hash_password(password: &str) -> Result<String, CoreError> {
    let phc = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| CoreError::Crypto(format!("argon2id hash failed: {e}")))?;
    Ok(phc.to_string())
}

/// Verifies a plaintext password against an Argon2id PHC hash string.
///
/// Returns `Ok(false)` on password mismatch and `Err` on malformed/unsupported hash strings.
pub fn verify_password(password: &str, phc_hash: &str) -> Result<bool, CoreError> {
    let parsed = PasswordHash::new(phc_hash)
        .map_err(|e| CoreError::Crypto(format!("invalid PHC password hash: {e}")))?;
    if parsed.algorithm.as_str() != "argon2id" {
        return Err(CoreError::Crypto(format!(
            "unsupported password hash algorithm: {}",
            parsed.algorithm.as_str()
        )));
    }
    match Argon2::default().verify_password(password.as_bytes(), &parsed) {
        Ok(()) => Ok(true),
        Err(PasswordHashError::PasswordInvalid) => Ok(false),
        Err(e) => Err(CoreError::Crypto(format!("argon2id verify failed: {e}"))),
    }
}

/// Encodes bytes as lowercase hexadecimal.
pub fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes lowercase hex-encoded SHA-256 (used uniformly for sessions, API tokens, and delete tokens).
pub fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    hex_encode_lower(digest.as_slice())
}

/// Computes lowercase hex-encoded BLAKE3 (dedicated to image content hashing/dedup).
pub fn blake3_hex(input: &[u8]) -> String {
    blake3::hash(input).to_hex().to_string()
}

/// Constant-time byte slice equality check (`subtle::ConstantTimeEq`).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Computes SHA-256 hex of `raw_token` and compares against `expected_sha256_hex` in constant time.
pub fn verify_token_hash(raw_token: &str, expected_sha256_hex: &str) -> bool {
    let actual = sha256_hex(raw_token.as_bytes());
    let expected_lower = expected_sha256_hex.to_ascii_lowercase();
    constant_time_eq(actual.as_bytes(), expected_lower.as_bytes())
}

/// Generates a high-entropy opaque bearer/session/delete token using `prefix` + URL-safe Base64.
///
/// Recommended `num_bytes = 32` (256-bit entropy).
pub fn generate_opaque_token(prefix: &str, num_bytes: usize) -> Result<String, CoreError> {
    if num_bytes < 16 {
        return Err(CoreError::Crypto(
            "opaque token must contain at least 16 random bytes".to_string(),
        ));
    }
    let mut buf = Zeroizing::new(vec![0u8; num_bytes]);
    fill_random_bytes(&mut buf)?;
    let encoded = URL_SAFE_NO_PAD.encode(&*buf);
    Ok(format!("{prefix}{encoded}"))
}

/// Returns a safe non-secret prefix for displaying API tokens in admin UI (e.g. `"xlm_a1b2c3"`).
pub fn token_display_prefix(token: &str, max_chars: usize) -> String {
    token.chars().take(max_chars).collect()
}

/// Generates a CSPRNG Base62 string of exact length `len` using rejection sampling (zero modulo bias).
pub fn generate_base62(len: usize) -> Result<String, CoreError> {
    // Largest multiple of 62 fitting in u8 is 248 (62 * 4); reject >= 248.
    const LIMIT: u8 = 248;
    let mut out = String::with_capacity(len);
    let mut buf = [0u8; 32];
    while out.len() < len {
        fill_random_bytes(&mut buf)?;
        for &byte in &buf {
            if byte < LIMIT {
                let idx = (byte % 62) as usize;
                out.push(BASE62_ALPHABET[idx] as char);
                if out.len() == len {
                    break;
                }
            }
        }
    }
    Ok(out)
}

/// Generates a CSPRNG Base62 [`ShortId`] with configurable length.
pub fn generate_short_id(len: usize) -> Result<ShortId, CoreError> {
    let raw = generate_base62(len)?;
    ShortId::parse(raw).map_err(CoreError::from)
}

/// Generates a CSPRNG Base62 [`ShareCode`] with configurable length.
pub fn generate_share_code(len: usize) -> Result<ShareCode, CoreError> {
    let raw = generate_base62(len)?;
    ShareCode::parse(raw).map_err(CoreError::from)
}

/// Generates a lowercase UUIDv4 string for `{uuid}` in `key_template`.
pub fn generate_object_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Generates a ULID string for per-request `trace_id` correlation.
pub fn generate_trace_id() -> String {
    ulid::Ulid::generate().to_string()
}
