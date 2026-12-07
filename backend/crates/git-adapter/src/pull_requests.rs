//! Explicit PR capability. A returned observation is not a review approval or a
//! merge receipt. Callers journal writes and reconcile uncertainty before retry.
use crate::{CommitSha, GitError};
use async_trait::async_trait;
use specspace_domain::BranchName;

pub const MAX_PR_BODY_BYTES: usize = 64 * 1024;
pub const MAX_PR_PAGES: u16 = 100;
pub const MAX_PR_COMMENT_BYTES: usize = 64 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullRequestNumber(u64);
impl PullRequestNumber {
    pub fn new(number: u64) -> Result<Self, PullRequestError> {
        if number == 0 || number > i64::MAX as u64 {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self(number))
    }
    pub fn get(self) -> u64 {
        self.0
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct PullRequestScope {
    repository_id: u64,
    branch: BranchName,
}

/// Repository-bound PR read that does not assume the PR's head branch name.
/// This is useful for verifying a supplied PR link while still requiring the
/// provider connection itself to be selected by a server-bound repository ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullRequestRepositoryScope {
    repository_id: u64,
}
impl PullRequestRepositoryScope {
    pub fn new(repository_id: u64) -> Result<Self, PullRequestError> {
        if repository_id == 0 {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self { repository_id })
    }
    pub fn repository_id(&self) -> u64 {
        self.repository_id
    }
}
impl PullRequestScope {
    pub fn new(repository_id: u64, branch: BranchName) -> Result<Self, PullRequestError> {
        if repository_id == 0 {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self {
            repository_id,
            branch,
        })
    }
    pub fn repository_id(&self) -> u64 {
        self.repository_id
    }
    pub fn branch(&self) -> &BranchName {
        &self.branch
    }
}
/// Exact bounded metadata; no client URL, base override, or PR state mutation.
#[derive(Clone, PartialEq, Eq)]
pub struct PullRequestContent {
    title: String,
    body: String,
}
impl PullRequestContent {
    pub fn new(title: String, body: String) -> Result<Self, PullRequestError> {
        if !(3..=120).contains(&title.chars().count())
            || title.trim().is_empty()
            || title.chars().any(char::is_control)
            || body.len() > MAX_PR_BODY_BYTES
            || body.contains('\0')
        {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self { title, body })
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn body(&self) -> &str {
        &self.body
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}
/// Provider receipt for an exact-head squash merge. It is evidence of the
/// provider operation only; callers still need durable authorization and
/// independent reachability reconciliation.
pub struct SquashMergeReceipt {
    pub number: PullRequestNumber,
    pub expected_head: CommitSha,
    pub merge_commit: CommitSha,
}
/// Bounded provider-generated squash commit metadata. Callers must construct
/// this from the immutable approved proposal snapshot, never request fields.
#[derive(Clone, PartialEq, Eq)]
pub struct SquashCommitMessage {
    title: String,
    body: String,
}
impl SquashCommitMessage {
    pub fn new(title: String, body: String) -> Result<Self, PullRequestError> {
        if !(3..=120).contains(&title.chars().count())
            || title.trim().is_empty()
            || title.chars().any(char::is_control)
            || body.len() > 16 * 1024
            || body.contains('\0')
        {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self { title, body })
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn body(&self) -> &str {
        &self.body
    }
}
/// Provider observation. Deliberately no Debug/Serialize/Deserialize: bodies may
/// contain private proposal context and do not become browser-owned authority.
pub struct PullRequest {
    pub id: u64,
    pub node_id: String,
    pub number: PullRequestNumber,
    pub repository_id: u64,
    pub branch: BranchName,
    pub head: CommitSha,
    pub target: CommitSha,
    pub state: PullRequestState,
    pub draft: bool,
    /// GitHub may return null while computing mergeability. Unknown is never
    /// treated as conflict-free by merge admission.
    pub mergeable: Option<bool>,
    pub title: String,
    pub body: String,
    pub url: String,
}
/// Read-only provider lifecycle metadata. Deliberately no Debug/serialization and
/// no title/body. A reported merge still requires independent Git verification;
/// it is never evidence of site approval or release.
pub struct PullRequestLifecycle {
    pub id: u64,
    pub node_id: String,
    pub number: PullRequestNumber,
    pub repository_id: u64,
    pub branch: BranchName,
    pub head: CommitSha,
    pub target: CommitSha,
    pub state: PullRequestState,
    pub draft: bool,
    pub url: String,
    pub closed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub merged_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Present only for a merged PR. Open/closed test-merge candidates are omitted.
    pub merge_commit: Option<CommitSha>,
}
/// A system observer can obtain this capability without PR mutation methods.
#[async_trait]
pub trait PullRequestLifecycleProvider: Send + Sync {
    async fn pull_request_lifecycle(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError>;

    async fn pull_request_lifecycle_in_repository(
        &self,
        _scope: &PullRequestRepositoryScope,
        _number: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError> {
        Err(PullRequestError::InvalidInput)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullRequestPage {
    page: u16,
    limit: u8,
}
impl PullRequestPage {
    pub fn new(page: u16, limit: u8) -> Result<Self, PullRequestError> {
        if !(1..=MAX_PR_PAGES).contains(&page) || !(1..=100).contains(&limit) {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self { page, limit })
    }
    pub fn page(self) -> u16 {
        self.page
    }
    pub fn limit(self) -> u8 {
        self.limit
    }
}
pub struct PullRequestListing {
    pub items: Vec<PullRequest>,
    pub next: Option<PullRequestPage>,
}
/// Provider-originated conversation only. This deliberately carries no review
/// decision or approval authority and is not serializable or Debug-printable.
pub struct PullRequestComment {
    pub id: u64,
    pub node_id: String,
    pub author: String,
    pub body: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}
pub struct PullRequestCommentListing {
    pub items: Vec<PullRequestComment>,
    pub next: Option<PullRequestPage>,
}
/// An operation-bound site comment. The provider adapter embeds the operation
/// marker in the posted body and reconciles it before retrying an uncertain
/// write, preventing an outbox replay from publishing the same comment twice.
pub struct PullRequestCommentContent {
    operation_id: uuid::Uuid,
    body: String,
}
impl PullRequestCommentContent {
    pub fn new(operation_id: uuid::Uuid, body: String) -> Result<Self, PullRequestError> {
        if operation_id.is_nil()
            || body.trim().is_empty()
            || body.len() + 64 > MAX_PR_COMMENT_BYTES
            || body.contains('\0')
            || body.contains("<!-- specspace-outbox:")
        {
            return Err(PullRequestError::InvalidInput);
        }
        Ok(Self { operation_id, body })
    }
    pub fn operation_id(&self) -> uuid::Uuid {
        self.operation_id
    }
    pub fn body(&self) -> &str {
        &self.body
    }
    pub fn marker(&self) -> String {
        format!("<!-- specspace-outbox:{} -->", self.operation_id)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum PullRequestError {
    InvalidInput,
    NotFound,
    NotOpen,
    Draft,
    HeadMismatch,
    InvalidResponse,
    Provider(GitError),
}
#[async_trait]
pub trait PullRequestProvider: Send + Sync {
    async fn pull_request(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
    ) -> Result<PullRequest, PullRequestError>;
    /// All states. Exhaustion must be proven before callers infer absence.
    async fn pull_requests(
        &self,
        scope: &PullRequestScope,
        page: PullRequestPage,
    ) -> Result<PullRequestListing, PullRequestError>;
    /// Creates a draft. Readiness and merge require separate explicit capabilities.
    async fn create_pull_request(
        &self,
        scope: &PullRequestScope,
        content: &PullRequestContent,
    ) -> Result<PullRequest, PullRequestError>;
    /// Updates title/body only; never retargets, reopens or merges a PR.
    async fn update_pull_request(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        content: &PullRequestContent,
    ) -> Result<PullRequest, PullRequestError>;
}

/// A separate mutation capability. Constructing a read-only PR adapter does
/// not imply that a caller may merge; application code must journal and
/// authorize the operation before invoking this method.
#[async_trait]
pub trait PullRequestMergeProvider: Send + Sync {
    async fn squash_merge(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        expected_head: &CommitSha,
        message: &SquashCommitMessage,
    ) -> Result<SquashMergeReceipt, PullRequestError>;
}

/// Conversation synchronization is separate from lifecycle, review, and merge
/// capabilities. Provider-authored comments remain informational data.
#[async_trait]
pub trait PullRequestConversationProvider: Send + Sync {
    async fn pull_request_comments(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        page: PullRequestPage,
    ) -> Result<PullRequestCommentListing, PullRequestError>;

    async fn create_pull_request_comment(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        content: &PullRequestCommentContent,
    ) -> Result<PullRequestComment, PullRequestError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifiers_page_bounds_and_metadata_limits_are_explicit() {
        assert!(PullRequestNumber::new(0).is_err());
        assert!(PullRequestNumber::new(u64::MAX).is_err());
        assert_eq!(PullRequestNumber::new(42).unwrap().get(), 42);
        for (page, size) in [(0, 1), (101, 1), (1, 0), (1, 101)] {
            assert!(PullRequestPage::new(page, size).is_err());
        }
        assert!(PullRequestContent::new("abc\n".into(), "body".into()).is_err());
        assert!(PullRequestContent::new("אבג".repeat(41), "body".into()).is_err());
        assert!(
            PullRequestContent::new("Synthetic".into(), "x".repeat(MAX_PR_BODY_BYTES + 1)).is_err()
        );
        let text =
            PullRequestContent::new("כותרת".into(), "body\n<!-- identity -->".into()).unwrap();
        assert_eq!(text.title(), "כותרת");
        assert_eq!(text.body(), "body\n<!-- identity -->");
        assert!(
            PullRequestCommentContent::new(
                uuid::Uuid::new_v4(),
                "reply <!-- specspace-outbox:spoof -->".into()
            )
            .is_err()
        );
    }
}
