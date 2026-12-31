//! `reqwest 0.13.5` adapter implementing `opendal 0.60.0`'s [`HttpTransport`].
//!
//! The workspace enables `opendal` with `default-features = false` (no bundled HTTP client).
//! Constructing a [`ReqwestHttpTransport`] and attaching it via
//! `BackendOptions::http_transport` enables S3 / R2 / OSS / COS backends using the
//! workspace-locked `reqwest` (`rustls`) stack without modifying root `Cargo.toml`.

use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::http::{Request, Response};
use bytes::Bytes;
use futures_core::Stream;
use opendal::{Buffer, Error as OdError, ErrorKind, HttpBody, HttpRedirect, HttpTransport, HttpTransporter};

/// Default TCP connect timeout for outbound object storage requests.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default per-request read/response timeout for outbound object storage requests.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Wrapper making a `Send` byte stream `Sync + Unpin` without `unsafe` so it satisfies
/// `opendal::HttpBody::new`.
struct SyncByteStream {
    inner: Mutex<Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send + 'static>>>,
}

impl SyncByteStream {
    fn new(stream: impl Stream<Item = reqwest::Result<Bytes>> + Send + 'static) -> Self {
        Self {
            inner: Mutex::new(Box::pin(stream)),
        }
    }
}

impl Stream for SyncByteStream {
    type Item = opendal::Result<Buffer>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(Buffer::from(chunk)))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(map_reqwest_error(err)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// [`opendal::HttpTransport`] backed by a pooled `reqwest::Client`.
#[derive(Clone, Debug)]
pub struct ReqwestHttpTransport {
    client: reqwest::Client,
}

impl ReqwestHttpTransport {
    /// Builds a transport with default timeouts and rustls TLS configuration.
    /// Also installs the process-wide `reqsign` crypto provider needed by S3/R2/OSS/COS signers.
    pub fn new() -> Result<Self, xlmage_core::CoreError> {
        install_reqsign_crypto_provider();
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(60))
            .build()
            .map_err(|e| {
                xlmage_core::CoreError::Config(format!("failed to build storage HTTP client: {e}"))
            })?;
        Ok(Self { client })
    }

    /// Wraps a caller-supplied `reqwest::Client`.
    pub fn from_client(client: reqwest::Client) -> Self {
        install_reqsign_crypto_provider();
        Self { client }
    }

    /// Converts this adapter into an erased [`opendal::HttpTransporter`].
    pub fn into_transporter(self) -> HttpTransporter {
        HttpTransporter::new(self)
    }
}

/// Installs a zero-extra-dependency `reqsign_core::crypto::CryptoProvider` using workspace `sha2`,
/// pure-Rust RFC 3174 SHA-1 (for OSS/COS HMAC-SHA1 signing), and OS CSPRNG.
#[cfg(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos"
))]
pub fn install_reqsign_crypto_provider() {
    let _ = opendal::reqsign_core::crypto::install_default(WorkspaceCryptoProvider);
}

#[cfg(not(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos"
)))]
pub fn install_reqsign_crypto_provider() {}

#[cfg(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos"
))]
#[derive(Debug)]
struct WorkspaceCryptoProvider;

#[cfg(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos"
))]
impl opendal::reqsign_core::crypto::CryptoProvider for WorkspaceCryptoProvider {
    fn sha1(&self, input: &[u8]) -> opendal::reqsign_core::Result<[u8; 20]> {
        Ok(sha1_digest(input))
    }

    fn sha256(&self, input: &[u8]) -> opendal::reqsign_core::Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(input);
        let mut out = [0u8; 32];
        out.copy_from_slice(digest.as_slice());
        Ok(out)
    }

    fn hmac_sha1(&self, key: &[u8], input: &[u8]) -> opendal::reqsign_core::Result<[u8; 20]> {
        Ok(hmac_sha1(key, input))
    }

    fn hmac_sha256(&self, key: &[u8], input: &[u8]) -> opendal::reqsign_core::Result<[u8; 32]> {
        Ok(crate::auth::hmac_sha256(key, input))
    }

    fn fill_random(&self, dest: &mut [u8]) -> opendal::reqsign_core::Result<()> {
        xlmage_core::security::crypto::fill_random_bytes(dest)
            .map_err(|e| opendal::reqsign_core::Error::unexpected(e.to_string()))
    }
}

/// Pure-Rust FIPS 180-4 / RFC 3174 SHA-1 used strictly for cloud signer compatibility (e.g. OSS/COS).
#[cfg(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos",
    test
))]
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 80];
        let (words, _) = chunk.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

#[cfg(any(
    feature = "storage-s3",
    feature = "storage-r2",
    feature = "storage-oss",
    feature = "storage-cos",
    test
))]
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let digest = sha1_digest(key);
        k_block[..20].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(BLOCK_SIZE + message.len());
    for &b in &k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(message);
    let inner_hash = sha1_digest(&inner);

    let mut outer = Vec::with_capacity(BLOCK_SIZE + 20);
    for &b in &k_block {
        outer.push(b ^ 0x5c);
    }
    outer.extend_from_slice(&inner_hash);
    sha1_digest(&outer)
}

impl HttpTransport for ReqwestHttpTransport {
    async fn fetch(&self, req: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let redirect_override = req
            .extensions()
            .get::<HttpRedirect>()
            .map(|r| r.uri().original_uri().to_string());
        let (parts, body) = req.into_parts();
        let target_uri = redirect_override.unwrap_or_else(|| parts.uri.to_string());

        let mut builder = self.client.request(parts.method, &target_uri);
        for (name, value) in &parts.headers {
            builder = builder.header(name, value);
        }

        let payload = body.to_bytes();
        if !payload.is_empty() {
            builder = builder.body(payload);
        }

        let resp = builder.send().await.map_err(map_reqwest_error)?;
        let status = resp.status();
        let version = resp.version();
        let headers = resp.headers().clone();
        let content_length = resp.content_length();
        let stream = SyncByteStream::new(resp.bytes_stream());

        let mut http_resp = Response::new(HttpBody::new(stream, content_length));
        *http_resp.status_mut() = status;
        *http_resp.version_mut() = version;
        *http_resp.headers_mut() = headers;
        Ok(http_resp)
    }
}

fn map_reqwest_error(err: reqwest::Error) -> OdError {
    let temporary = err.is_timeout() || err.is_connect() || err.is_request() || err.is_body();
    // Keep error message concise and avoid echoing full signed URLs.
    let summary = if err.is_timeout() {
        "storage HTTP request timed out"
    } else if err.is_connect() {
        "storage HTTP connection failed"
    } else if err.is_body() {
        "storage HTTP body transfer failed"
    } else {
        "storage HTTP request failed"
    };
    let mut od_err = OdError::new(ErrorKind::Unexpected, summary).set_source(err.without_url());
    if temporary {
        od_err = od_err.set_temporary();
    }
    od_err
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_hmac_sha1_match_rfc_vectors() {
        let abc = sha1_digest(b"abc");
        assert_eq!(
            xlmage_core::hex_encode_lower(&abc),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        // RFC 2202 test case 2
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            xlmage_core::hex_encode_lower(&mac),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
    }
}
