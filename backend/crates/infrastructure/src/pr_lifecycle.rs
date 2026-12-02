//! Fenced observation of an already-bound PR, plus a separate local workflow
//! projection. Neither capability establishes site approval or release.
mod journal;
mod workflow;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specspace_application::{
    book::BookError,
    comparison_reader::{BoundProviderFactory, ComparisonReadError, RepositoryBinding},
    pr_lifecycle::PrLifecycleProviderFactory,
    pr_sync::PrProviderError,
};
use specspace_domain::BranchName;
use specspace_git_adapter::{
    CommitSha, GitError,
    pull_requests::{
        PullRequestError, PullRequestLifecycle, PullRequestNumber, PullRequestScope,
        PullRequestState,
    },
};
use sqlx::{FromRow, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;
pub use workflow::{ProviderWorkflowDispatcher, ProviderWorkflowWork};

#[derive(Debug, PartialEq, Eq)]
pub enum PrLifecycleWork {
    Idle,
    Observed(Uuid, Option<Uuid>),
    Deferred(Uuid),
    Superseded(Uuid),
    LeaseLost(Uuid),
}
#[derive(Debug, PartialEq, Eq)]
pub enum PrLifecycleError {
    Unavailable,
}
impl From<sqlx::Error> for PrLifecycleError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    proposal_version: i64,
    proposal_state: String,
    repository_version: i64,
    binding_operation: Uuid,
    remote_id: String,
    installation_id: String,
    branch: String,
    pr_number: i64,
    provider_id: String,
    node_id: String,
}
#[derive(FromRow)]
struct Lease {
    proposal_id: Uuid,
    organization_id: Uuid,
    repository_id: Uuid,
    scope: sqlx::types::Json<Scope>,
    worker: Uuid,
    attempt: i32,
}
struct Failure {
    reason: &'static str,
    delay: u32,
    cooldown: bool,
}
impl Failure {
    fn new(reason: &'static str, delay: u32) -> Self {
        Self {
            reason,
            delay,
            cooldown: false,
        }
    }
    fn git(error: GitError) -> Self {
        match error {
            GitError::RateLimited {
                retry_after_seconds,
            } => Self {
                reason: "RATE_LIMITED",
                delay: retry_after_seconds
                    .unwrap_or(30)
                    .clamp(1, u64::from(u32::MAX)) as u32,
                cooldown: true,
            },
            _ => Self::new("PROVIDER_UNAVAILABLE", 30),
        }
    }
    fn pr(error: PullRequestError) -> Self {
        match error {
            PullRequestError::Provider(error) => Self::git(error),
            _ => Self::new("PROVIDER_UNAVAILABLE", 30),
        }
    }
}
pub struct PrLifecycleObserver {
    pool: PgPool,
    source: Arc<dyn PrLifecycleProviderFactory>,
    git: Arc<dyn BoundProviderFactory>,
    worker: Uuid,
}
impl PrLifecycleObserver {
    pub fn new(
        pool: PgPool,
        source: Arc<dyn PrLifecycleProviderFactory>,
        git: Arc<dyn BoundProviderFactory>,
    ) -> Self {
        Self {
            pool,
            source,
            git,
            worker: Uuid::new_v4(),
        }
    }
    pub async fn run_once(&self) -> Result<PrLifecycleWork, PrLifecycleError> {
        let Some(lease) = journal::claim(&self.pool, self.worker).await? else {
            return Ok(PrLifecycleWork::Idle);
        };
        let result = tokio::time::timeout(Duration::from_secs(40), self.observe(&lease))
            .await
            .unwrap_or_else(|_| Err(Failure::new("TIMED_OUT", 30)));
        journal::publish(&self.pool, &lease, result).await
    }
    async fn observe(&self, lease: &Lease) -> Result<serde_json::Value, Failure> {
        let number = |s: &str| {
            s.parse::<u64>()
                .ok()
                .filter(|v| *v > 0)
                .ok_or_else(|| Failure::new("CONFIGURATION_CHANGED", 300))
        };
        let binding = RepositoryBinding {
            repository: lease.repository_id,
            remote_id: number(&lease.scope.remote_id)?,
            installation_id: number(&lease.scope.installation_id)?,
        };
        let scope = PullRequestScope::new(
            binding.remote_id,
            BranchName::parse(&lease.scope.branch)
                .map_err(|_| Failure::new("CONFIGURATION_CHANGED", 300))?,
        )
        .map_err(Failure::pr)?;
        let pr_number = PullRequestNumber::new(
            u64::try_from(lease.scope.pr_number)
                .map_err(|_| Failure::new("CONFIGURATION_CHANGED", 300))?,
        )
        .map_err(Failure::pr)?;
        let provider_id = number(&lease.scope.provider_id)?;
        let provider = self
            .source
            .pr_lifecycle_provider_bound(&binding)
            .await
            .map_err(|error| match error {
                PrProviderError::Source(BookError::Provider(error)) => Failure::git(error),
                PrProviderError::BindingChanged => Failure::new("CONFIGURATION_CHANGED", 300),
                _ => Failure::new("PROVIDER_UNAVAILABLE", 30),
            })?;
        let read = |result: Result<PullRequestLifecycle, PullRequestError>| match result {
            Ok(pr) => Ok(Some(pr)),
            Err(PullRequestError::NotFound) => Ok(None),
            Err(error) => Err(Failure::pr(error)),
        };
        let first = read(provider.pull_request_lifecycle(&scope, pr_number).await)?;
        let validate = |pr: &PullRequestLifecycle| {
            if pr.id != provider_id
                || pr.node_id != lease.scope.node_id
                || pr.number != pr_number
                || pr.repository_id != binding.remote_id
                || pr.branch != *scope.branch()
            {
                return Err(Failure::new("CONFIGURATION_CHANGED", 300));
            }
            let valid = match pr.state {
                PullRequestState::Open => {
                    pr.closed_at.is_none() && pr.merged_at.is_none() && pr.merge_commit.is_none()
                }
                PullRequestState::Closed => {
                    pr.closed_at.is_some() && pr.merged_at.is_none() && pr.merge_commit.is_none()
                }
                PullRequestState::Merged => {
                    pr.closed_at.is_some() && pr.merged_at.is_some() && pr.merge_commit.is_some()
                }
            };
            if valid {
                Ok(())
            } else {
                Err(Failure::new("PROVIDER_UNAVAILABLE", 30))
            }
        };
        if let Some(pr) = &first {
            validate(pr)?;
        }
        let mut main: Option<CommitSha> = None;
        let mut reachable = false;
        if let Some(pr) = first
            .as_ref()
            .filter(|pr| pr.state == PullRequestState::Merged)
        {
            let git = self
                .git
                .provider_bound(&binding)
                .await
                .map_err(|error| match error {
                    ComparisonReadError::Provider(error)
                    | ComparisonReadError::Source(BookError::Provider(error)) => {
                        Failure::git(error)
                    }
                    ComparisonReadError::ContextChanged
                    | ComparisonReadError::InvalidConfiguration => {
                        Failure::new("CONFIGURATION_CHANGED", 300)
                    }
                    _ => Failure::new("PROVIDER_UNAVAILABLE", 30),
                })?;
            let initial = git.main_head().await.map_err(Failure::git)?;
            reachable = git
                .is_ancestor(
                    pr.merge_commit.as_ref().expect("validated merge commit"),
                    &initial,
                )
                .await
                .map_err(Failure::git)?;
            if git.main_head().await.map_err(Failure::git)? != initial {
                return Err(Failure::new("MOVING", 5));
            }
            main = Some(initial);
        }
        let second = read(provider.pull_request_lifecycle(&scope, pr_number).await)?;
        if let Some(pr) = &second {
            validate(pr)?;
        }
        let stable = match (&first, &second) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.head == b.head
                    && a.target == b.target
                    && a.state == b.state
                    && a.draft == b.draft
                    && a.closed_at == b.closed_at
                    && a.merged_at == b.merged_at
                    && a.merge_commit == b.merge_commit
            }
            _ => false,
        };
        if !stable {
            return Err(Failure::new("MOVING", 5));
        }
        let state = match first.as_ref().map(|pr| pr.state) {
            None => "MISSING",
            Some(PullRequestState::Open) => "OPEN",
            Some(PullRequestState::Closed) => "CLOSED",
            Some(PullRequestState::Merged) if reachable => "MERGED",
            Some(PullRequestState::Merged) => "MERGE_UNCONFIRMED",
        };
        Ok(
            serde_json::json!({"state":state,"draft":first.as_ref().map(|pr|pr.draft),"head_sha":first.as_ref().map(|pr|pr.head.as_str()),"target_sha":first.as_ref().map(|pr|pr.target.as_str()),"merge_commit_sha":first.as_ref().and_then(|pr|pr.merge_commit.as_ref().map(CommitSha::as_str)),"main_sha":main.as_ref().map(CommitSha::as_str),"closed_at":first.as_ref().and_then(|pr|pr.closed_at.map(|t|t.to_rfc3339())),"merged_at":first.as_ref().and_then(|pr|pr.merged_at.map(|t|t.to_rfc3339()))}),
        )
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let result = tokio::select! {biased;_=stop.wait_for(|v|*v)=>break,result=tokio::time::timeout(Duration::from_secs(60),self.run_once())=>result};
            let delay = match &result {
                Ok(Ok(PrLifecycleWork::Idle | PrLifecycleWork::LeaseLost(_)))
                | Ok(Err(_))
                | Err(_) => Duration::from_secs(2),
                _ => Duration::ZERO,
            };
            match result {
                Ok(Ok(PrLifecycleWork::Idle)) => {}
                Ok(Ok(work)) => tracing::info!(?work, "PR lifecycle observed"),
                Ok(Err(_)) => tracing::warn!("PR lifecycle observation unavailable"),
                Err(_) => tracing::warn!("PR lifecycle observation timed out"),
            }
            tokio::select! {_=stop.wait_for(|v|*v)=>break,_=tokio::time::sleep(delay)=>{}}
        }
    }
}
