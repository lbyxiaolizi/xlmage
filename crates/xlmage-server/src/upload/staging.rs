//! Hybrid RAM/disk upload staging with streaming BLAKE3 + SHA-256 hashing and single RAII cleanup.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xlmage_core::CoreError;
use xlmage_core::security::{generate_object_uuid, hex_encode_lower};

use super::IN_MEMORY_SPOOL_LIMIT;

/// RAII guard guaranteeing temporary upload files are deleted exactly once on every exit path.
pub(super) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(super) fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("TempFileGuard path already cleaned up")
    }

    pub(super) async fn cleanup(mut self) {
        if let Some(path) = self.path.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) enum StagedPayload {
    Memory(Bytes),
    File(TempFileGuard),
}

impl StagedPayload {
    pub(super) async fn cleanup(self) {
        if let Self::File(guard) = self {
            guard.cleanup().await;
        }
    }
}

pub(super) struct StagedUpload {
    pub payload: StagedPayload,
    pub original_filename: String,
    pub blake3_hex: String,
    pub sha256_hex: String,
}

impl StagedUpload {
    pub(super) async fn read_header(&self, max_len: usize) -> Result<Vec<u8>, CoreError> {
        match &self.payload {
            StagedPayload::Memory(mem) => {
                let len = max_len.min(mem.len());
                Ok(mem[..len].to_vec())
            }
            StagedPayload::File(guard) => {
                let mut header_buf = vec![0u8; max_len];
                let mut f = tokio::fs::File::open(guard.path())
                    .await
                    .map_err(|e| CoreError::Internal(format!("failed reopening temp file: {e}")))?;
                let n = f.read(&mut header_buf).await.map_err(|e| {
                    CoreError::Internal(format!("failed reading temp file header: {e}"))
                })?;
                header_buf.truncate(n);
                Ok(header_buf)
            }
        }
    }

    /// Consumes the staged upload and returns all bytes (zero-copy for memory, single read + async unlink for disk).
    pub(super) async fn into_bytes(self) -> Result<Bytes, CoreError> {
        match self.payload {
            StagedPayload::Memory(mem) => Ok(mem),
            StagedPayload::File(guard) => {
                let read_res = tokio::fs::read(guard.path()).await;
                guard.cleanup().await;
                read_res
                    .map(Bytes::from)
                    .map_err(|e| CoreError::Internal(format!("failed reading temp upload: {e}")))
            }
        }
    }

    pub(super) async fn cleanup(self) {
        self.payload.cleanup().await;
    }
}

/// Incremental upload spooler keeping payloads `<= 4 MiB` in RAM and spilling strictly larger
/// payloads to a UUID-named temp file guarded by [`TempFileGuard`].
pub(super) struct StagedWriter<'a> {
    temp_dir: &'a Path,
    max_bytes: u64,
    mem_buf: Vec<u8>,
    spilled: Option<(TempFileGuard, tokio::fs::File)>,
    blake3_hasher: blake3::Hasher,
    sha256_hasher: Sha256,
    total: u64,
}

impl<'a> StagedWriter<'a> {
    pub(super) fn new(temp_dir: &'a Path, max_bytes: u64) -> Self {
        Self {
            temp_dir,
            max_bytes,
            mem_buf: Vec::new(),
            spilled: None,
            blake3_hasher: blake3::Hasher::new(),
            sha256_hasher: Sha256::new(),
            total: 0,
        }
    }

    pub(super) async fn push_chunk(&mut self, chunk: &[u8]) -> Result<(), CoreError> {
        self.total = self.total.saturating_add(chunk.len() as u64);
        if self.total > self.max_bytes {
            let err = CoreError::FileTooLarge {
                actual: self.total,
                limit: self.max_bytes,
            };
            self.cleanup().await;
            return Err(err);
        }

        self.blake3_hasher.update(chunk);
        self.sha256_hasher.update(chunk);

        if let Some((_, ref mut file)) = self.spilled {
            if let Err(e) = file.write_all(chunk).await {
                self.cleanup().await;
                return Err(CoreError::Internal(format!(
                    "failed writing upload temp file: {e}"
                )));
            }
        } else if self.mem_buf.len().saturating_add(chunk.len()) <= IN_MEMORY_SPOOL_LIMIT {
            if self.mem_buf.is_empty() {
                self.mem_buf
                    .reserve(chunk.len().clamp(16 * 1024, IN_MEMORY_SPOOL_LIMIT));
            }
            self.mem_buf.extend_from_slice(chunk);
        } else {
            let temp_path = self
                .temp_dir
                .join(format!("{}.upload", generate_object_uuid()));
            let guard = TempFileGuard::new(temp_path.clone());
            let mut file = match tokio::fs::File::create(&temp_path).await {
                Ok(f) => f,
                Err(e) => {
                    guard.cleanup().await;
                    return Err(CoreError::Internal(format!(
                        "failed to create upload temp file: {e}"
                    )));
                }
            };
            if !self.mem_buf.is_empty() {
                if let Err(e) = file.write_all(&self.mem_buf).await {
                    drop(file);
                    guard.cleanup().await;
                    return Err(CoreError::Internal(format!(
                        "failed spilling upload buffer: {e}"
                    )));
                }
                self.mem_buf = Vec::new();
            }
            if let Err(e) = file.write_all(chunk).await {
                drop(file);
                guard.cleanup().await;
                return Err(CoreError::Internal(format!(
                    "failed writing upload temp file: {e}"
                )));
            }
            self.spilled = Some((guard, file));
        }

        Ok(())
    }

    pub(super) async fn finish(mut self, original_filename: String) -> Result<StagedUpload, CoreError> {
        let payload = if let Some((guard, mut file)) = self.spilled.take() {
            if let Err(e) = file.flush().await {
                drop(file);
                guard.cleanup().await;
                return Err(CoreError::Internal(format!(
                    "failed flushing upload temp file: {e}"
                )));
            }
            drop(file);
            StagedPayload::File(guard)
        } else {
            if self.total == 0 {
                return Err(CoreError::InvalidRequest("uploaded file is empty".to_string()));
            }
            StagedPayload::Memory(Bytes::from(std::mem::take(&mut self.mem_buf)))
        };

        let blake3_hex = self.blake3_hasher.finalize().to_hex().to_string();
        let sha256_hex = hex_encode_lower(self.sha256_hasher.finalize().as_slice());

        Ok(StagedUpload {
            payload,
            original_filename,
            blake3_hex,
            sha256_hex,
        })
    }

    pub(super) async fn cleanup(&mut self) {
        if let Some((guard, file)) = self.spilled.take() {
            drop(file);
            guard.cleanup().await;
        }
    }
}

pub(super) async fn stream_field_to_staged(
    temp_dir: &Path,
    mut field: axum::extract::multipart::Field<'_>,
    original_filename: String,
    max_bytes: u64,
) -> Result<StagedUpload, CoreError> {
    let mut writer = StagedWriter::new(temp_dir, max_bytes);

    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                writer.push_chunk(&chunk).await?;
            }
            Ok(None) => break,
            Err(e) => {
                writer.cleanup().await;
                return Err(CoreError::InvalidRequest(format!(
                    "failed reading upload stream: {}",
                    e.body_text()
                )));
            }
        }
    }

    writer.finish(original_filename).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xlmage-staging-test-{label}-{}-{}",
            std::process::id(),
            generate_object_uuid()
        ));
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    fn count_upload_files(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .expect("read test temp dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".upload"))
            .count()
    }

    #[tokio::test]
    async fn exact_4mib_stays_in_memory_without_creating_temp_file() {
        let dir = test_temp_dir("exact-4mib");
        let mut writer = StagedWriter::new(&dir, IN_MEMORY_SPOOL_LIMIT as u64 + 1024);

        // Push exact 4 MiB split across multiple chunks.
        let half = vec![0x5Au8; IN_MEMORY_SPOOL_LIMIT / 2];
        writer.push_chunk(&half).await.expect("first half");
        writer.push_chunk(&half).await.expect("second half");

        assert_eq!(count_upload_files(&dir), 0);
        let staged = writer.finish("exact.bin".to_string()).await.expect("finish");
        assert!(matches!(staged.payload, StagedPayload::Memory(_)));
        assert_eq!(count_upload_files(&dir), 0);

        let full = vec![0x5Au8; IN_MEMORY_SPOOL_LIMIT];
        assert_eq!(staged.blake3_hex, blake3::hash(&full).to_hex().to_string());
        let bytes = staged.into_bytes().await.expect("into_bytes");
        assert_eq!(bytes.len(), IN_MEMORY_SPOOL_LIMIT);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn four_mib_plus_one_spills_to_temp_file_and_cleans_up_on_success() {
        let dir = test_temp_dir("4mib-plus-1-ok");
        let mut writer = StagedWriter::new(&dir, IN_MEMORY_SPOOL_LIMIT as u64 + 1024);

        let exact = vec![0xA5u8; IN_MEMORY_SPOOL_LIMIT];
        writer.push_chunk(&exact).await.expect("exact 4 MiB");
        assert_eq!(count_upload_files(&dir), 0);

        writer.push_chunk(&[0x7F]).await.expect("spill byte");
        assert_eq!(count_upload_files(&dir), 1);

        let staged = writer.finish("spill.bin".to_string()).await.expect("finish");
        let temp_path = match &staged.payload {
            StagedPayload::File(guard) => guard.path().to_path_buf(),
            StagedPayload::Memory(_) => panic!("expected spilled temp file for 4 MiB + 1"),
        };
        assert!(temp_path.exists());

        let mut expected = exact;
        expected.push(0x7F);
        assert_eq!(staged.blake3_hex, blake3::hash(&expected).to_hex().to_string());

        let bytes = staged.into_bytes().await.expect("read and cleanup");
        assert_eq!(bytes.len(), IN_MEMORY_SPOOL_LIMIT + 1);
        assert_eq!(bytes[IN_MEMORY_SPOOL_LIMIT], 0x7F);
        assert!(!temp_path.exists());
        assert_eq!(count_upload_files(&dir), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn spilled_temp_file_is_cleaned_up_on_drop_and_over_limit_error() {
        let dir = test_temp_dir("spill-drop-err");

        // Drop path removes file via TempFileGuard::drop.
        let temp_path = {
            let mut writer = StagedWriter::new(&dir, IN_MEMORY_SPOOL_LIMIT as u64 + 1024);
            writer
                .push_chunk(&vec![0x11u8; IN_MEMORY_SPOOL_LIMIT + 1])
                .await
                .expect("spill");
            let staged = writer.finish("drop.bin".to_string()).await.expect("finish");
            let p = match &staged.payload {
                StagedPayload::File(guard) => guard.path().to_path_buf(),
                StagedPayload::Memory(_) => panic!("expected temp file"),
            };
            assert!(p.exists());
            p
        };
        assert!(!temp_path.exists());
        assert_eq!(count_upload_files(&dir), 0);

        // Over-limit error after spilling cleans up temp file asynchronously.
        let mut writer = StagedWriter::new(&dir, IN_MEMORY_SPOOL_LIMIT as u64 + 2);
        writer
            .push_chunk(&vec![0x22u8; IN_MEMORY_SPOOL_LIMIT + 1])
            .await
            .expect("within limit");
        assert_eq!(count_upload_files(&dir), 1);

        let err = writer
            .push_chunk(&[0x22u8, 0x22u8])
            .await
            .expect_err("must reject over limit");
        assert!(matches!(err, CoreError::FileTooLarge { .. }));
        assert_eq!(count_upload_files(&dir), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
