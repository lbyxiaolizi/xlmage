//! `[V1]` content moderation plugin trait and MVP no-op implementation (`docs/design.md` 6.4).

use async_trait::async_trait;

use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModerationInput<'a> {
    pub image_id: i64,
    pub short_id: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModerationVerdict {
    Allow,
    Quarantine { score: f32, reason: String },
    Reject { score: f32, reason: String },
}

#[async_trait]
pub trait ModerationProvider: Send + Sync {
    fn name(&self) -> &'static str;
    async fn check(&self, input: ModerationInput<'_>) -> Result<ModerationVerdict, CoreError>;
}

/// Default MVP moderation provider that permits all uploaded images.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopModerationProvider;

#[async_trait]
impl ModerationProvider for NoopModerationProvider {
    fn name(&self) -> &'static str {
        "noop"
    }

    async fn check(&self, _input: ModerationInput<'_>) -> Result<ModerationVerdict, CoreError> {
        Ok(ModerationVerdict::Allow)
    }
}
