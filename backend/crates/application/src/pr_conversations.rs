//! Separate provider conversation capability. Comments never grant review or
//! merge authority.
use crate::{comparison_reader::RepositoryBinding, pr_sync::PrProviderError};
use async_trait::async_trait;
use specspace_git_adapter::pull_requests::PullRequestConversationProvider;
use std::sync::Arc;

#[async_trait]
pub trait PrConversationProviderFactory: Send + Sync {
    async fn pr_conversation_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestConversationProvider>, PrProviderError>;
}
