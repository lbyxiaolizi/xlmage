//! Standalone single-thread BLAKE3 WASM crate for client-side streaming precheck.
//!
//! Strictly single-threaded (no `SharedArrayBuffer`, no Rayon, no COOP/COEP dependency).
//! Built with `blake3` `pure` feature and `wasm-bindgen`.

use wasm_bindgen::prelude::wasm_bindgen;

/// Incremental, single-threaded BLAKE3 hasher exposed to JavaScript/Workers.
#[wasm_bindgen]
pub struct StreamingBlake3Hasher {
    inner: blake3::Hasher,
}

#[wasm_bindgen]
impl StreamingBlake3Hasher {
    /// Creates a new streaming BLAKE3 hasher initialized to the empty state.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            inner: blake3::Hasher::new(),
        }
    }

    /// Feeds the next chunk of input bytes into the hasher.
    pub fn update(&mut self, chunk: &[u8]) {
        self.inner.update(chunk);
    }

    /// Returns the lowercase 64-char hex BLAKE3 digest without consuming the hasher state.
    pub fn finalize_hex(&self) -> String {
        self.inner.finalize().to_hex().to_string()
    }

    /// Resets the hasher back to its initial empty state for reuse.
    pub fn reset(&mut self) {
        self.inner.reset();
    }
}

impl Default for StreamingBlake3Hasher {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the lowercase 64-char hex BLAKE3 digest for a byte slice in one call.
#[wasm_bindgen]
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Returns the crate version string (`CARGO_PKG_VERSION`).
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Official BLAKE3 `test_vectors.json` input generator: byte `i` is `i % 251`.
    fn official_pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn official_empty_and_single_byte_vectors() {
        // Official BLAKE3 test_vectors.json: input_len = 0
        const EMPTY_HEX: &str =
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
        // Official BLAKE3 test_vectors.json: input_len = 1 ([0x00])
        const ONE_BYTE_HEX: &str =
            "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213";

        assert_eq!(blake3_hex(b""), EMPTY_HEX);
        assert_eq!(blake3_hex(&[0u8]), ONE_BYTE_HEX);

        let mut hasher = StreamingBlake3Hasher::new();
        assert_eq!(hasher.finalize_hex(), EMPTY_HEX);
        hasher.update(&[]);
        assert_eq!(hasher.finalize_hex(), EMPTY_HEX);
        hasher.update(&[0u8]);
        assert_eq!(hasher.finalize_hex(), ONE_BYTE_HEX);
    }

    #[test]
    fn official_multi_chunk_vector_1025_streaming() {
        // Official BLAKE3 test_vectors.json: input_len = 1025 (first 32 bytes / 64 hex chars).
        // Crosses the 1024-byte chunk boundary into a parent Merkle tree node.
        const VEC_1025_HEX: &str =
            "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444";

        let input = official_pattern(1025);
        assert_eq!(blake3_hex(&input), VEC_1025_HEX);

        for chunk_size in [1, 7, 63, 64, 65, 251, 512, 1023, 1024, 1025, 4096] {
            let mut hasher = StreamingBlake3Hasher::new();
            for chunk in input.chunks(chunk_size) {
                hasher.update(chunk);
            }
            assert_eq!(
                hasher.finalize_hex(),
                VEC_1025_HEX,
                "mismatch for chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn streaming_matches_oneshot_across_multi_block_lengths() {
        let lengths = [0, 1, 63, 64, 65, 1023, 1024, 1025, 2048, 2049, 4096, 65536, 131_073];
        let chunk_sizes = [1, 13, 64, 1023, 1024, 1025, 16_384, 65_549];

        for len in lengths {
            let data = official_pattern(len);
            let expected = blake3_hex(&data);
            assert_eq!(expected.len(), 64);

            for chunk_size in chunk_sizes {
                let mut hasher = StreamingBlake3Hasher::default();
                for chunk in data.chunks(chunk_size) {
                    hasher.update(chunk);
                }
                assert_eq!(
                    hasher.finalize_hex(),
                    expected,
                    "len={len}, chunk_size={chunk_size}"
                );
            }
        }
    }

    #[test]
    fn finalize_is_non_destructive_and_reset_clears_state() {
        let data = official_pattern(2500);
        let expected_full = blake3_hex(&data);
        let expected_empty = blake3_hex(b"");

        let mut hasher = StreamingBlake3Hasher::new();
        hasher.update(&data[..1024]);
        let mid = hasher.finalize_hex();
        assert_eq!(mid, blake3_hex(&data[..1024]));
        assert_eq!(hasher.finalize_hex(), mid);

        hasher.update(&data[1024..]);
        assert_eq!(hasher.finalize_hex(), expected_full);

        hasher.reset();
        assert_eq!(hasher.finalize_hex(), expected_empty);

        hasher.update(&data);
        assert_eq!(hasher.finalize_hex(), expected_full);
    }

    #[test]
    fn version_returns_package_version() {
        assert_eq!(version(), env!("CARGO_PKG_VERSION"));
        assert!(!version().is_empty());
    }
}
