//! Read-only capability selection for a system PR lifecycle observer. Resolving
//! this connection is not permission to apply proposal state or infer approval.
use crate::{comparison_reader::RepositoryBinding, pr_sync::PrProviderError};
use async_trait::async_trait;
use specspace_git_adapter::pull_requests::PullRequestLifecycleProvider;
use std::sync::Arc;

#[async_trait]
pub trait PrLifecycleProviderFactory: Send + Sync {
    async fn pr_lifecycle_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestLifecycleProvider>, PrProviderError>;
}
