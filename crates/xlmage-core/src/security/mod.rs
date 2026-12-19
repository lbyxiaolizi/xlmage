//! Security primitives: AEAD SecretBox, Argon2id, opaque tokens, Base62 IDs,
//! key-template rendering, SSRF validation, and trusted-proxy IP parsing.

pub mod crypto;
pub mod key_template;
pub mod proxy;
pub mod ssrf;

pub use crypto::{
    ENVELOPE_VERSION, KeyContext, MIN_MASTER_KEY_BYTES, NONCE_LEN, SecretBox, blake3_hex,
    constant_time_eq, fill_random_bytes, generate_base62, generate_master_key,
    generate_master_key_base64, generate_object_uuid, generate_opaque_token, generate_share_code,
    generate_short_id, generate_trace_id, hash_password, hex_encode_lower, sha256_hex,
    token_display_prefix, verify_password, verify_token_hash,
};
pub use key_template::{KeyTemplateContext, render_key_template};
pub use proxy::{TrustedProxies, join_public_url, normalize_public_base_url};
pub use ssrf::{
    OutboundUrlPolicy, check_safe_outbound_url, is_forbidden_ip, is_forbidden_ipv4,
    is_forbidden_ipv6, validate_resolved_addrs,
};
