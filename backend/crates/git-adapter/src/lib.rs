//! Server-owned Git provider configuration. No client-supplied provider URLs.
pub mod app_auth;
pub mod blob;
pub mod checks;
pub mod enforcement;
pub mod github;
pub mod pull_requests;
pub use pull_requests::SquashCommitMessage;
pub mod receipt;
pub mod webhooks;
pub use receipt::CommitReceipt;

use async_trait::async_trait;
use specspace_domain::{BranchName, RepositoryPath};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CommitSha(String);

impl CommitSha {
    pub fn parse(value: impl Into<String>) -> Result<Self, GitError> {
        let value = value.into();
        if !(40..=128).contains(&value.len())
            || value.len() % 2 != 0
            || !value.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(GitError::InvalidInput);
        }
        Ok(Self(value.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitError {
    InvalidInput,
    BranchMissing,
    FileMissing,
    BranchExists,
    HeadMismatch,
    /// The requested three-way branch merge has content conflicts. The target
    /// branch was not updated; callers must collect conflict stages before
    /// asking the user to resolve anything.
    MergeConflict,
    Unauthorized,
    RateLimited {
        retry_after_seconds: Option<u64>,
    },
    ProviderUnavailable,
    ProviderRejected,
    ResponseTooLarge,
    InvalidResponse,
    /// A mutation may have succeeded. Reconcile the operation before retrying.
    ResultUnknown,
    /// The write may have succeeded; wait before observing/reconciling it.
    ResultUnknownWithRetryAfter {
        retry_after_seconds: u64,
    },
}

impl GitError {
    pub(crate) fn uncertain_readback(self) -> Self {
        match self {
            Self::RateLimited {
                retry_after_seconds: Some(seconds),
            }
            | Self::ResultUnknownWithRetryAfter {
                retry_after_seconds: seconds,
            } => Self::ResultUnknownWithRetryAfter {
                retry_after_seconds: seconds,
            },
            _ => Self::ResultUnknown,
        }
    }
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for GitError {}

pub enum FileChange {
    Put {
        path: RepositoryPath,
        content: Vec<u8>,
    },
    Delete {
        path: RepositoryPath,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMode {
    Regular,
    Executable,
}

/// Result of merging an exact target commit into an exact branch head. Conflict
/// entries expose bounded stage identifiers so the application can show base,
/// ours, and theirs without treating provider bytes as user-approved content.
pub struct MergeIntoBranchResult {
    pub head: CommitSha,
    pub conflicts: Vec<MergeConflictEntry>,
}

pub struct MergeConflictEntry {
    pub path: RepositoryPath,
    pub base_blob: Option<CommitSha>,
    pub ours_blob: Option<CommitSha>,
    pub theirs_blob: Option<CommitSha>,
}

#[derive(Clone)]
pub struct FileEntry {
    pub path: RepositoryPath,
    pub blob_sha: CommitSha,
    pub size: u64,
    pub mode: FileMode,
}

pub struct CommitMetadata {
    pub sha: CommitSha,
    pub committed_at: chrono::DateTime<chrono::Utc>,
    pub parents: Vec<CommitSha>,
}

pub struct CommitRequest<'a> {
    pub operation_id: Uuid,
    pub branch: &'a BranchName,
    pub expected_head: &'a CommitSha,
    pub message: &'a str,
    pub actor_id: Uuid,
    pub changes: &'a [FileChange],
}

/// Read/write foundation. PR, merge and checks are added as explicit capabilities
/// when implemented; no default methods pretend those operations succeeded.
#[async_trait]
pub trait GitProvider: Send + Sync {
    async fn main_head(&self) -> Result<CommitSha, GitError>;
    async fn branch_head(&self, branch: &BranchName) -> Result<CommitSha, GitError>;
    async fn create_branch(
        &self,
        branch: &BranchName,
        source: &CommitSha,
    ) -> Result<CommitSha, GitError>;
    async fn commit(&self, request: CommitRequest<'_>) -> Result<CommitSha, GitError>;
    /// Merge `target` into `branch` only when it is still at `expected_head`.
    /// Implementations must never force-update the ref and must verify a
    /// successful write before returning a new head.
    async fn merge_into_branch(
        &self,
        operation_id: Uuid,
        actor_id: Uuid,
        branch: &BranchName,
        expected_head: &CommitSha,
        target: &CommitSha,
    ) -> Result<MergeIntoBranchResult, GitError>;
    /// Returns bounded base/ours/theirs blob identifiers for a rejected
    /// three-way merge. Implementations without this evidence return `None`.
    async fn merge_conflict_stages(
        &self,
        base: &CommitSha,
        ours: &CommitSha,
        theirs: &CommitSha,
    ) -> Result<Option<Vec<MergeConflictEntry>>, GitError> {
        let _ = (base, ours, theirs);
        Ok(None)
    }
    async fn read_text(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
    ) -> Result<String, GitError>;
    /// Raw commit-pinned blob, bounded before fetching/decoding (maximum 5MiB).
    async fn read_bytes(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, GitError>;
    async fn list_files(&self, commit: &CommitSha) -> Result<Vec<FileEntry>, GitError>;
    async fn commit_metadata(&self, commit: &CommitSha) -> Result<CommitMetadata, GitError>;
    /// Immutable commit evidence for reconciliation. Matching trailers alone
    /// never prove intended file contents, branch reachability or authorization.
    async fn commit_receipt(&self, commit: &CommitSha) -> Result<CommitReceipt, GitError>;
    /// Provider-selected common ancestor for the two exact commits. This is a
    /// diff base, not evidence of merge readiness or an authorization decision.
    async fn merge_base(&self, left: &CommitSha, right: &CommitSha) -> Result<CommitSha, GitError>;
    async fn is_ancestor(
        &self,
        ancestor: &CommitSha,
        descendant: &CommitSha,
    ) -> Result<bool, GitError>;
}
