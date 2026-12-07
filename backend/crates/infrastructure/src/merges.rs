//! Server admission for the durable squash-merge journal. Provider facts are
//! sampled outside transactions, then actor, snapshot and binding are locked
//! and revalidated before the repository lock and write job are committed.
use crate::review_readiness::{
    CapturedReadiness, FreshReadinessError, PgReviewReadiness, ReadinessError,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use specspace_application::{
    comparison_reader::BoundProviderFactory,
    merge_admission::{MergeAccepted, MergeGateFacts, MergeRequest, assess_merge_gate},
    native_enforcement::{
        EnforcementProviderError, EnforcementProviderFactory, RequiredChecksConclusion, assess,
        assess_required_checks,
    },
    pr_lifecycle::PrLifecycleProviderFactory,
    pr_sync::{PrMergeProviderFactory, PrProviderError, PrProviderFactory},
    review_check_publication::{CheckProviderError, RequiredCheckProviderFactory},
    review_readiness::{ReadinessConclusion, ReadinessGate},
};
use specspace_domain::policy::Role;
use specspace_git_adapter::{
    CommitSha, GitProvider, SquashCommitMessage,
    checks::CommitCheckScope,
    enforcement::EnforcementScope,
    pull_requests::{PullRequestError, PullRequestNumber, PullRequestScope, PullRequestState},
};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum MergeStoreError {
    Invalid,
    NotFound,
    Forbidden,
    Stale,
    Busy,
    IdempotencyMismatch,
    InvalidRecord,
    Fresh(FreshReadinessError),
    PrProvider(PrProviderError),
    PullRequest(PullRequestError),
    Checks(CheckProviderError),
    Enforcement(EnforcementProviderError),
    Unavailable,
    LeaseLost,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct MergeHistoryItem {
    pub proposal_id: Uuid,
    pub number: i64,
    pub title: String,
    pub branch: String,
    pub merge_commit_sha: String,
    pub observed_main_sha: String,
    pub merged_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorationSource {
    pub organization_id: Uuid,
    pub repository_id: Uuid,
    pub source_operation_id: Uuid,
    pub merged_proposal_id: Uuid,
    pub proposal_number: i64,
    pub title: String,
    pub team_id: Uuid,
    pub merge_commit_sha: String,
    pub merge_parent_sha: String,
    pub observed_main_sha: String,
    pub remote_id: String,
    pub installation_id: String,
}
impl From<sqlx::Error> for MergeStoreError {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error().and_then(|e| e.constraint()) {
            Some("merge_repository_locks_pkey") => Self::Busy,
            Some("proposal_active_git_mutation") => Self::Busy,
            Some("git_operations_organization_id_actor_id_kind_idempotency_key_key") => {
                Self::IdempotencyMismatch
            }
            _ => Self::Unavailable,
        }
    }
}
impl From<ReadinessError> for MergeStoreError {
    fn from(error: ReadinessError) -> Self {
        match error {
            ReadinessError::Invalid => Self::Invalid,
            ReadinessError::NotFound => Self::NotFound,
            ReadinessError::Unavailable => Self::Unavailable,
        }
    }
}
impl From<FreshReadinessError> for MergeStoreError {
    fn from(error: FreshReadinessError) -> Self {
        match error {
            FreshReadinessError::Stored(error) => error.into(),
            other => Self::Fresh(other),
        }
    }
}

#[derive(FromRow)]
struct PrBinding {
    pr_number: i64,
    provider_id: String,
}

#[derive(FromRow)]
struct Replay {
    proposal_id: Uuid,
    snapshot_id: Uuid,
    job_id: Uuid,
    request_hash: String,
}

pub struct PgMerges {
    pool: PgPool,
    readiness: PgReviewReadiness,
}

pub struct MergeWorker {
    journal: Arc<PgMerges>,
    refs: Arc<dyn BoundProviderFactory>,
    prs: Arc<dyn PrProviderFactory>,
    merge: Arc<dyn PrMergeProviderFactory>,
    enforcement: Arc<dyn EnforcementProviderFactory>,
    checks: Arc<dyn RequiredCheckProviderFactory>,
    lifecycle: Arc<dyn PrLifecycleProviderFactory>,
    worker: Uuid,
    timeout: Duration,
}
pub struct MergeWorkerProviders {
    pub refs: Arc<dyn BoundProviderFactory>,
    pub prs: Arc<dyn PrProviderFactory>,
    pub merge: Arc<dyn PrMergeProviderFactory>,
    pub enforcement: Arc<dyn EnforcementProviderFactory>,
    pub checks: Arc<dyn RequiredCheckProviderFactory>,
    pub lifecycle: Arc<dyn PrLifecycleProviderFactory>,
}
impl MergeWorker {
    pub fn new(
        journal: Arc<PgMerges>,
        providers: MergeWorkerProviders,
        timeout: Duration,
    ) -> Result<Self, MergeStoreError> {
        if !(Duration::from_secs(30)..=Duration::from_secs(900)).contains(&timeout) {
            return Err(MergeStoreError::Invalid);
        }
        Ok(Self {
            journal,
            refs: providers.refs,
            prs: providers.prs,
            merge: providers.merge,
            enforcement: providers.enforcement,
            checks: providers.checks,
            lifecycle: providers.lifecycle,
            worker: Uuid::new_v4(),
            timeout,
        })
    }
    pub async fn run_once(&self) -> Result<MergeWork, MergeStoreError> {
        let Some(lease) = self.journal.claim(self.worker, 60).await? else {
            return Ok(MergeWork::Idle);
        };
        let deadline = tokio::time::Instant::now() + self.timeout;
        let result = tokio::time::timeout_at(deadline, self.execute(&lease)).await;
        match result {
            Ok(Ok(disposition)) => Ok(MergeWork::Completed(lease.job, disposition)),
            Ok(Err(code)) => {
                self.journal.defer(&lease, code).await?;
                Ok(MergeWork::Deferred(lease.job))
            }
            Err(_) => {
                self.journal.defer(&lease, "MERGE_TIMEOUT").await?;
                Ok(MergeWork::Deferred(lease.job))
            }
        }
    }
    async fn execute(&self, l: &MergeLease) -> Result<String, &'static str> {
        let binding = specspace_application::comparison_reader::RepositoryBinding {
            repository: l.repository,
            remote_id: l.remote_id.parse().map_err(|_| "MERGE_INVALID_BINDING")?,
            installation_id: l
                .installation_id
                .parse()
                .map_err(|_| "MERGE_INVALID_BINDING")?,
        };
        let refs = self
            .refs
            .provider_bound(&binding)
            .await
            .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
        let first = self
            .journal
            .read_phase(l)
            .await
            .map_err(|_| "MERGE_JOURNAL_UNAVAILABLE")?;
        let main = refs
            .main_head()
            .await
            .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
        self.journal
            .heartbeat(l, 60)
            .await
            .map_err(|_| "MERGE_LEASE_LOST")?;
        let head = CommitSha::parse(&l.head).map_err(|_| "MERGE_INVALID_INTENT")?;
        if !first {
            if main.as_str() != l.target {
                return self
                    .finish_failure(l, "SUPERSEDED", "MERGE_BASE_ADVANCED")
                    .await;
            }
            if !self
                .journal
                .lease_current(l)
                .await
                .map_err(|_| "MERGE_AUTHORITY_CHANGED")?
            {
                return self
                    .finish_failure(l, "NOT_MERGED", "MERGE_AUTHORITY_CHANGED")
                    .await;
            }
            let branch = specspace_domain::BranchName::parse(&l.branch)
                .map_err(|_| "MERGE_INVALID_INTENT")?;
            if refs
                .branch_head(&branch)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?
                != head
            {
                return self
                    .finish_failure(l, "NOT_MERGED", "MERGE_HEAD_CHANGED")
                    .await;
            }
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            let capture = self
                .journal
                .read_authority(l)
                .await
                .map_err(|_| "MERGE_AUTHORITY_CHANGED")?;
            if capture.is_none() {
                return self
                    .finish_failure(l, "NOT_MERGED", "MERGE_AUTHORITY_CHANGED")
                    .await;
            }
            let prn =
                PullRequestNumber::new(l.pr_number as u64).map_err(|_| "MERGE_INVALID_INTENT")?;
            let scope = PullRequestScope::new(binding.remote_id, branch.clone())
                .map_err(|_| "MERGE_INVALID_INTENT")?;
            let prs = self
                .prs
                .pr_provider_bound(&binding)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            let pr = prs
                .pull_request(&scope, prn)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            if pr.id.to_string() != l.provider_id
                || pr.head != head
                || pr.target.as_str() != l.target
                || pr.state != PullRequestState::Open
                || pr.draft
                || pr.mergeable != Some(true)
            {
                return self
                    .finish_failure(l, "NOT_MERGED", "MERGE_PR_CHANGED")
                    .await;
            }
            let app_id = self
                .enforcement
                .configured_app_id()
                .ok_or("MERGE_APP_UNAVAILABLE")?;
            let enforcement = self
                .enforcement
                .enforcement_provider_bound(&binding)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            let native = enforcement
                .native_enforcement(
                    &EnforcementScope::new(binding.remote_id, app_id)
                        .map_err(|_| "MERGE_INVALID_BINDING")?,
                )
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            let checks = self
                .checks
                .required_check_provider_bound(&binding)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            let observations = checks
                .required_check_observations(
                    &CommitCheckScope::new(binding.remote_id, head.clone())
                        .map_err(|_| "MERGE_INVALID_INTENT")?,
                )
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            let assessment = assess(&native);
            if !assessment.fully_enforced()
                || !assessment.squash_configured
                || assess_required_checks(&native, &observations)
                    != RequiredChecksConclusion::Success
            {
                return self
                    .finish_failure(l, "NOT_MERGED", "MERGE_GATES_CHANGED")
                    .await;
            }
            let capture = capture.ok_or("MERGE_AUTHORITY_CHANGED")?;
            let message = self.message(l, &capture).await?;
            let provider = self
                .merge
                .pr_merge_provider_bound(&binding)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            let main2 = refs
                .main_head()
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            let final_authority = self
                .journal
                .read_authority(l)
                .await
                .map_err(|_| "MERGE_AUTHORITY_CHANGED")?
                .ok_or("MERGE_AUTHORITY_CHANGED")?;
            if main2 != main
                || refs
                    .branch_head(&branch)
                    .await
                    .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?
                    != head
                || final_authority.authority_digest != capture.authority_digest
            {
                return Err("MERGE_CONTEXT_MOVED");
            }
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            self.journal
                .mark_started(l, &capture.authority_digest)
                .await
                .map_err(|_| "MERGE_JOURNAL_UNAVAILABLE")?;
            let receipt = provider
                .squash_merge(&scope, prn, &head, &message)
                .await
                .map_err(|_| "MERGE_RESULT_UNCERTAIN")?;
            if receipt.number != prn || receipt.expected_head != head {
                return Err("MERGE_RECEIPT_INVALID");
            }
            self.reconcile(l, refs.as_ref(), Some(receipt.merge_commit))
                .await
        } else {
            self.reconcile(l, refs.as_ref(), None).await
        }
    }
    async fn message(
        &self,
        l: &MergeLease,
        capture: &CapturedReadiness,
    ) -> Result<SquashCommitMessage, &'static str> {
        let title = &capture.title;
        let number = capture.proposal_number;
        let author = capture.metadata.context.author_id;
        let name: String =
            sqlx::query_scalar("SELECT coalesce(display_name,username) FROM users WHERE id=$1")
                .bind(author)
                .fetch_one(&self.journal.pool)
                .await
                .map_err(|_| "MERGE_INVALID_INTENT")?;
        let mut rows:Vec<(Uuid,String,String)>=sqlx::query_as("SELECT DISTINCT d.reviewer_id,u.username,d.domain FROM official_review_effective e JOIN official_reviews d ON d.id=e.review_id JOIN memberships m ON m.organization_id=d.organization_id AND m.user_id=d.reviewer_id JOIN users u ON u.id=d.reviewer_id WHERE e.organization_id=$1 AND e.proposal_id=$2 AND e.snapshot_id=$3 AND d.decision IN ('APPROVE','APPROVE_ALL') AND u.status='ACTIVE' ORDER BY d.reviewer_id,d.domain").bind(l.organization).bind(l.proposal).bind(l.snapshot).fetch_all(&self.journal.pool).await.map_err(|_|"MERGE_INVALID_INTENT")?;
        rows.sort();
        let approvals = rows
            .iter()
            .map(|(_, u, d)| format!("- {u} ({d})"))
            .collect::<Vec<_>>()
            .join("\n");
        let body = format!(
            "Branch: {}\nAuthor: {name}\nApprovals:\n{}",
            l.branch,
            if approvals.is_empty() {
                "- none"
            } else {
                &approvals
            }
        );
        let _ = capture;
        let _ = l;
        SquashCommitMessage::new(format!("Merge #{number}: {title}"), body)
            .map_err(|_| "MERGE_MESSAGE_INVALID")
    }
    async fn finish_failure(
        &self,
        l: &MergeLease,
        disposition: &str,
        code: &'static str,
    ) -> Result<String, &'static str> {
        let started = self
            .journal
            .read_phase(l)
            .await
            .map_err(|_| "MERGE_JOURNAL_UNAVAILABLE")?;
        if started {
            return Err(code);
        }
        self.journal
            .reject_before_write(l, disposition, code)
            .await
            .map_err(|_| "MERGE_JOURNAL_UNAVAILABLE")?;
        Ok(disposition.into())
    }
    async fn reconcile(
        &self,
        l: &MergeLease,
        git: &dyn GitProvider,
        receipt: Option<CommitSha>,
    ) -> Result<String, &'static str> {
        let branch =
            specspace_domain::BranchName::parse(&l.branch).map_err(|_| "MERGE_INVALID_INTENT")?;
        let main = git
            .main_head()
            .await
            .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
        self.journal
            .heartbeat(l, 60)
            .await
            .map_err(|_| "MERGE_LEASE_LOST")?;
        let binding = specspace_application::comparison_reader::RepositoryBinding {
            repository: l.repository,
            remote_id: l.remote_id.parse().map_err(|_| "MERGE_INVALID_BINDING")?,
            installation_id: l
                .installation_id
                .parse()
                .map_err(|_| "MERGE_INVALID_BINDING")?,
        };
        let scope = PullRequestScope::new(
            l.remote_id.parse().map_err(|_| "MERGE_INVALID_BINDING")?,
            branch,
        )
        .map_err(|_| "MERGE_INVALID_INTENT")?;
        let provider = self
            .lifecycle
            .pr_lifecycle_provider_bound(&binding)
            .await
            .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
        let pr = provider
            .pull_request_lifecycle(
                &scope,
                PullRequestNumber::new(l.pr_number as u64).map_err(|_| "MERGE_INVALID_INTENT")?,
            )
            .await
            .map_err(|_| "MERGE_RESULT_UNCERTAIN")?;
        self.journal
            .heartbeat(l, 60)
            .await
            .map_err(|_| "MERGE_LEASE_LOST")?;
        let commit = receipt.clone().or(pr.merge_commit.clone());
        if let Some(commit) = commit {
            if pr.state != PullRequestState::Merged {
                return Err("MERGE_RESULT_UNCERTAIN");
            }
            let expected_id = l
                .provider_id
                .parse::<u64>()
                .map_err(|_| "MERGE_INVALID_INTENT")?;
            if pr.id != expected_id
                || pr.number.get() != l.pr_number as u64
                || pr.head.as_str() != l.head
                || pr.target.as_str() != l.target
                || receipt.as_ref().is_some_and(|expected| expected != &commit)
            {
                return Err("MERGE_RESULT_UNCERTAIN");
            }
            if !git
                .is_ancestor(&commit, &main)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?
            {
                return Err("MERGE_RESULT_UNCERTAIN");
            }
            let current = git
                .main_head()
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?;
            self.journal
                .heartbeat(l, 60)
                .await
                .map_err(|_| "MERGE_LEASE_LOST")?;
            if !git
                .is_ancestor(&main, &current)
                .await
                .map_err(|_| "MERGE_PROVIDER_UNAVAILABLE")?
            {
                return Err("MERGE_RESULT_UNCERTAIN");
            }
            self.journal
                .resolve(l, "MERGED", Some(&commit), Some(&current), "")
                .await
                .map_err(|_| "MERGE_JOURNAL_UNAVAILABLE")?;
            Ok("MERGED".into())
        } else {
            Err("MERGE_RESULT_UNCERTAIN")
        }
    }
    pub async fn run(self, mut stopped: watch::Receiver<bool>) {
        loop {
            if *stopped.borrow() {
                break;
            }
            if let Err(e) = self.run_once().await {
                tracing::error!(error=?e,"merge worker failed")
            }
            tokio::select! {_=tokio::time::sleep(Duration::from_millis(500))=>{},changed=stopped.changed()=>if changed.is_err()||*stopped.borrow(){break}}
        }
    }
}

#[derive(Clone)]
pub struct MergeLease {
    operation: Uuid,
    job: Uuid,
    organization: Uuid,
    proposal: Uuid,
    repository: Uuid,
    actor: Uuid,
    snapshot: Uuid,
    pr_number: i64,
    provider_id: String,
    branch: String,
    remote_id: String,
    installation_id: String,
    head: String,
    target: String,
    configuration_version: i64,
    policy_version: i64,
    fingerprint: String,
    worker: Uuid,
    attempt: i32,
}
impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for MergeLease {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            operation: row.try_get("operation")?,
            job: row.try_get("job")?,
            organization: row.try_get("organization")?,
            proposal: row.try_get("proposal")?,
            repository: row.try_get("repository")?,
            actor: row.try_get("actor")?,
            snapshot: row.try_get("snapshot")?,
            pr_number: row.try_get("pr_number")?,
            provider_id: row.try_get("provider_id")?,
            branch: row.try_get("branch")?,
            remote_id: row.try_get("remote_id")?,
            installation_id: row.try_get("installation_id")?,
            head: row.try_get("head")?,
            target: row.try_get("target")?,
            configuration_version: row.try_get("configuration_version")?,
            policy_version: row.try_get("policy_version")?,
            fingerprint: row.try_get("fingerprint")?,
            worker: row.try_get("worker")?,
            attempt: row.try_get("attempt")?,
        })
    }
}
impl MergeLease {
    pub fn job_id(&self) -> Uuid {
        self.job
    }
    pub fn operation_id(&self) -> Uuid {
        self.operation
    }
    pub fn attempts(&self) -> i32 {
        self.attempt
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum MergeWork {
    Idle,
    Completed(Uuid, String),
    Deferred(Uuid),
    LeaseLost(Uuid),
}
pub struct MergeTarget {
    pub actor: Uuid,
    pub proposal: Uuid,
    pub snapshot: Uuid,
}
pub struct MergeProviders<'a> {
    pub refs: &'a dyn BoundProviderFactory,
    pub prs: &'a dyn PrProviderFactory,
    pub enforcement: &'a dyn EnforcementProviderFactory,
    pub checks: &'a dyn RequiredCheckProviderFactory,
}
pub struct MergeAdmissionProviders {
    pub refs: Arc<dyn BoundProviderFactory>,
    pub prs: Arc<dyn PrProviderFactory>,
    pub enforcement: Arc<dyn EnforcementProviderFactory>,
    pub checks: Arc<dyn RequiredCheckProviderFactory>,
}

impl PgMerges {
    pub fn new(pool: PgPool) -> Self {
        Self {
            readiness: PgReviewReadiness::new(pool.clone()),
            pool,
        }
    }

    /// Return successful, journaled merges in repositories the actor can read.
    /// The merge result is immutable evidence; current membership and the
    /// registered GitHub/main binding are checked on every read.
    pub async fn history(
        &self,
        actor: Uuid,
        repository: Uuid,
    ) -> Result<Vec<MergeHistoryItem>, MergeStoreError> {
        if actor.is_nil() || repository.is_nil() {
            return Err(MergeStoreError::Invalid);
        }
        #[derive(sqlx::FromRow)]
        struct Row {
            proposal_id: Uuid,
            number: i64,
            title: String,
            branch: String,
            merge_commit_sha: String,
            observed_main_sha: String,
            merged_at: chrono::DateTime<chrono::Utc>,
        }
        let rows = sqlx::query_as::<_, Row>(
            "SELECT p.id AS proposal_id,p.number,p.title,i.branch,x.merge_commit_sha,x.observed_main_sha,x.created_at AS merged_at \
             FROM merge_results x JOIN merge_intents i ON i.operation_id=x.operation_id \
             JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id \
             JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id \
             JOIN memberships m ON m.organization_id=i.organization_id \
             JOIN users u ON u.id=m.user_id \
             WHERE i.repository_id=$1 AND m.user_id=$2 AND u.status='ACTIVE' \
               AND x.disposition='MERGED' AND p.state='MERGED' AND r.provider='GITHUB' AND r.default_branch='main' \
             ORDER BY x.created_at DESC,x.operation_id DESC LIMIT 100"
        ).bind(repository).bind(actor).fetch_all(&self.pool).await.map_err(|_| MergeStoreError::Unavailable)?;
        Ok(rows
            .into_iter()
            .map(|row| MergeHistoryItem {
                proposal_id: row.proposal_id,
                number: row.number,
                title: row.title,
                branch: row.branch,
                merge_commit_sha: row.merge_commit_sha,
                observed_main_sha: row.observed_main_sha,
                merged_at: row.merged_at,
            })
            .collect())
    }

    pub async fn may_restore(
        &self,
        actor: Uuid,
        repository: Uuid,
        merge_sha: &str,
    ) -> Result<bool, MergeStoreError> {
        if actor.is_nil() || repository.is_nil() || CommitSha::parse(merge_sha).is_err() {
            return Err(MergeStoreError::Invalid);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_results x JOIN merge_intents i ON i.operation_id=x.operation_id JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id JOIN users u ON u.id=m.user_id WHERE i.repository_id=$1 AND x.merge_commit_sha=$2 AND x.disposition='MERGED' AND p.state='MERGED' AND r.provider='GITHUB' AND r.default_branch='main' AND m.user_id=$3 AND u.status='ACTIVE')")
            .bind(repository).bind(merge_sha).bind(actor).fetch_one(&self.pool).await.map_err(|_| MergeStoreError::Unavailable)
    }

    /// Resolve creation metadata only for a successful journaled merge and a
    /// member who currently has proposal creation authority.
    pub async fn restoration_source(
        &self,
        actor: Uuid,
        repository: Uuid,
        merge_sha: &str,
    ) -> Result<Option<RestorationSource>, MergeStoreError> {
        if actor.is_nil() || repository.is_nil() || CommitSha::parse(merge_sha).is_err() {
            return Err(MergeStoreError::Invalid);
        }
        #[derive(sqlx::FromRow)]
        struct Row {
            organization_id: Uuid,
            repository_id: Uuid,
            source_operation_id: Uuid,
            merged_proposal_id: Uuid,
            proposal_number: i64,
            title: String,
            team_id: Uuid,
            merge_commit_sha: String,
            merge_parent_sha: String,
            observed_main_sha: String,
            remote_id: String,
            installation_id: String,
        }
        let row = sqlx::query_as::<_, Row>(
            "SELECT i.organization_id,i.repository_id,i.operation_id AS source_operation_id,p.id AS merged_proposal_id,p.number AS proposal_number,p.title,p.team_id,x.merge_commit_sha,i.expected_target AS merge_parent_sha,x.observed_main_sha,r.remote_id,r.installation_id \
             FROM merge_results x JOIN merge_intents i ON i.operation_id=x.operation_id \
             JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id \
             JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id \
             JOIN memberships m ON m.organization_id=i.organization_id JOIN users u ON u.id=m.user_id \
             WHERE i.repository_id=$1 AND x.merge_commit_sha=$2 AND x.disposition='MERGED' \
               AND p.state='MERGED' AND r.provider='GITHUB' AND r.default_branch='main' \
               AND m.user_id=$3 AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE'"
        )
        .bind(repository)
        .bind(merge_sha)
        .bind(actor)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| MergeStoreError::Unavailable)?;
        Ok(row.map(|row| RestorationSource {
            organization_id: row.organization_id,
            repository_id: row.repository_id,
            source_operation_id: row.source_operation_id,
            merged_proposal_id: row.merged_proposal_id,
            proposal_number: row.proposal_number,
            title: row.title,
            team_id: row.team_id,
            merge_commit_sha: row.merge_commit_sha,
            merge_parent_sha: row.merge_parent_sha,
            observed_main_sha: row.observed_main_sha,
            remote_id: row.remote_id,
            installation_id: row.installation_id,
        }))
    }

    /// Caller provides only the proposal/snapshot and an idempotency request.
    /// All authority, PR identity and provider facts are resolved server-side.
    pub async fn reserve(
        &self,
        target: MergeTarget,
        request: MergeRequest,
        providers: MergeAdmissionProviders,
    ) -> Result<MergeAccepted, MergeStoreError> {
        let MergeTarget {
            actor,
            proposal,
            snapshot,
        } = target;
        let refs = providers.refs.as_ref();
        let prs = providers.prs.as_ref();
        let enforcement = providers.enforcement.as_ref();
        let checks = providers.checks.as_ref();
        if [actor, proposal, snapshot, request.request_id]
            .iter()
            .any(Uuid::is_nil)
            || !valid_fingerprint(&request.expected_fingerprint)
        {
            return Err(MergeStoreError::Invalid);
        }
        let request_hash = request_hash(actor, proposal, snapshot, &request);
        if let Some(replay) = self
            .replay(actor, proposal, snapshot, &request, &request_hash)
            .await?
        {
            return Ok(replay);
        }
        // Authorization precedes even read-only provider calls.
        let current_role = self.current_role(actor, proposal).await?;
        let repository_busy: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM proposals p JOIN merge_repository_locks l \
             ON l.repository_id=p.repository_id AND l.organization_id=p.organization_id \
             WHERE p.id=$1 AND p.organization_id=l.organization_id)",
        )
        .bind(proposal)
        .fetch_one(&self.pool)
        .await?;
        if repository_busy {
            return Err(MergeStoreError::Busy);
        }

        let initial = self
            .readiness
            .fresh_capture(actor, proposal, snapshot, refs)
            .await?;
        check_fingerprint(&initial, &request.expected_fingerprint)?;
        let context = initial
            .context
            .as_ref()
            .ok_or(MergeStoreError::InvalidRecord)?;
        let head = CommitSha::parse(&initial.report.head_sha)
            .map_err(|_| MergeStoreError::InvalidRecord)?;
        let remote_id = context.connection.remote_id;
        let app_id = u64::try_from(initial.app_id.ok_or(MergeStoreError::Stale)?)
            .map_err(|_| MergeStoreError::InvalidRecord)?;
        if enforcement.configured_app_id() != Some(app_id) {
            return Err(MergeStoreError::Stale);
        }
        let pr_binding = self.pr_binding(proposal, snapshot, &initial).await?;
        let number = PullRequestNumber::new(
            u64::try_from(pr_binding.pr_number).map_err(|_| MergeStoreError::InvalidRecord)?,
        )
        .map_err(|_| MergeStoreError::InvalidRecord)?;
        let provider_id = pr_binding
            .provider_id
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .ok_or(MergeStoreError::InvalidRecord)?;
        let pr_scope = PullRequestScope::new(remote_id, context.branch.clone())
            .map_err(|_| MergeStoreError::InvalidRecord)?;
        let pr_provider = prs
            .pr_provider_bound(&context.connection)
            .await
            .map_err(MergeStoreError::PrProvider)?;
        let pull_request = pr_provider
            .pull_request(&pr_scope, number)
            .await
            .map_err(MergeStoreError::PullRequest)?;

        let enforcement_provider = enforcement
            .enforcement_provider_bound(&context.connection)
            .await
            .map_err(MergeStoreError::Enforcement)?;
        let enforcement_scope =
            EnforcementScope::new(remote_id, app_id).map_err(|_| MergeStoreError::InvalidRecord)?;
        let native = enforcement_provider
            .native_enforcement(&enforcement_scope)
            .await
            .map_err(|_| MergeStoreError::Stale)?;

        let check_provider = checks
            .required_check_provider_bound(&context.connection)
            .await
            .map_err(MergeStoreError::Checks)?;
        let check_scope = CommitCheckScope::new(remote_id, head.clone())
            .map_err(|_| MergeStoreError::InvalidRecord)?;
        let observations = check_provider
            .required_check_observations(&check_scope)
            .await
            .map_err(|_| MergeStoreError::Stale)?;
        let protection = assess(&native);
        let required_checks = assess_required_checks(&native, &observations);
        let gate = gate_facts(
            &initial,
            current_role,
            &pull_request,
            provider_id,
            &protection,
            required_checks,
        );
        assess_merge_gate(gate).map_err(|_| MergeStoreError::Stale)?;

        // Re-read live refs and current reviewer/blocker authority after all
        // provider calls. No successful earlier observation is cached.
        let fresh = self
            .readiness
            .fresh_capture(actor, proposal, snapshot, refs)
            .await?;
        check_fingerprint(&fresh, &request.expected_fingerprint)?;
        if !same_capture(&initial, &fresh) {
            return Err(MergeStoreError::Stale);
        }

        self.reserve_locked(
            MergeTarget {
                actor,
                proposal,
                snapshot,
            },
            &request,
            &request_hash,
            &fresh,
            &pr_binding,
        )
        .await
    }

    async fn read_phase(&self, l: &MergeLease) -> Result<bool, MergeStoreError> {
        Ok(
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1)")
                .bind(l.operation)
                .fetch_one(&self.pool)
                .await?,
        )
    }
    async fn lease_current(&self, l: &MergeLease) -> Result<bool, MergeStoreError> {
        Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_intents i JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=i.actor_id JOIN users u ON u.id=m.user_id JOIN organizations g ON g.id=i.organization_id WHERE i.operation_id=$1 AND p.state='MERGING' AND p.active_review_snapshot_id=i.snapshot_id AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND p.version=i.proposal_version AND p.review_configuration_version=i.configuration_version AND g.policy_version=i.policy_version AND r.current_main_sha=i.expected_target AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE')").bind(l.operation).fetch_one(&self.pool).await?)
    }
    async fn read_authority(
        &self,
        l: &MergeLease,
    ) -> Result<Option<CapturedReadiness>, MergeStoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        let loaded =
            PgReviewReadiness::capture_in(&mut tx, l.actor, l.proposal, l.snapshot, true, true)
                .await;
        tx.commit().await?;
        let Ok(mut capture) = loaded else {
            return Ok(None);
        };
        trust_worker_verified_refs(&mut capture);
        if capture.report.evaluation.conclusion != ReadinessConclusion::Success
            || capture.report.fingerprint != l.fingerprint
            || capture.report.head_sha != l.head
            || capture.report.target_sha != l.target
            || capture.report.policy_version != l.policy_version
            || capture.report.configuration_version != l.configuration_version
        {
            return Ok(None);
        }
        Ok(Some(capture))
    }

    async fn transaction(&self) -> Result<Transaction<'_, Postgres>, MergeStoreError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
    pub async fn claim(
        &self,
        worker: Uuid,
        seconds: i32,
    ) -> Result<Option<MergeLease>, MergeStoreError> {
        if worker.is_nil() || !(5..=300).contains(&seconds) {
            return Err(MergeStoreError::Invalid);
        }
        let mut tx = self.transaction().await?;
        sqlx::query("UPDATE git_operations o SET state='UNKNOWN',updated_at=clock_timestamp() FROM merge_intents i JOIN jobs j ON j.id=i.job_id WHERE i.operation_id=o.id AND j.kind='MERGE_PROPOSAL' AND j.state='RUNNING' AND j.leased_until<=clock_timestamp() AND o.state='RUNNING' AND EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id)").execute(&mut *tx).await?;
        let claimed:Option<(Uuid,Uuid,Uuid,i32)>=sqlx::query_as("WITH candidate AS (SELECT j.id FROM jobs j JOIN merge_intents i ON i.job_id=j.id JOIN git_operations o ON o.id=i.operation_id WHERE j.kind='MERGE_PROPOSAL' AND (j.attempts<j.max_attempts OR EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id)) AND j.available_at<=clock_timestamp() AND (j.state='QUEUED' OR (j.state='RUNNING' AND j.leased_until<=clock_timestamp())) AND o.state IN ('PENDING','UNKNOWN') AND NOT EXISTS(SELECT 1 FROM merge_results x WHERE x.operation_id=o.id) ORDER BY j.created_at,j.id FOR UPDATE OF j SKIP LOCKED LIMIT 1) UPDATE jobs j SET state='RUNNING',lease_owner=$1,attempts=attempts+1,leased_until=clock_timestamp()+make_interval(secs=>$2),heartbeat_at=clock_timestamp(),result=jsonb_build_object('phase','OBSERVING') FROM candidate c WHERE j.id=c.id RETURNING j.id,j.operation_id,j.organization_id,j.attempts").bind(worker).bind(f64::from(seconds)).fetch_optional(&mut *tx).await?;
        let Some((job, operation, organization, attempt)) = claimed else {
            tx.commit().await?;
            return Ok(None);
        };
        let lease:Option<MergeLease>=sqlx::query_as("SELECT operation_id AS operation,job_id AS job,organization_id AS organization,proposal_id AS proposal,repository_id AS repository,actor_id AS actor,snapshot_id AS snapshot,pr_number,provider_id,branch,remote_id,installation_id,expected_head AS head,expected_target AS target,proposal_version,configuration_version,policy_version,fingerprint,$2::uuid AS worker,$3::integer AS attempt FROM merge_intents WHERE operation_id=$1").bind(operation).bind(worker).bind(attempt).fetch_optional(&mut *tx).await?;
        let lease = lease.ok_or(MergeStoreError::InvalidRecord)?;
        debug_assert_eq!(lease.job, job);
        debug_assert_eq!(lease.organization, organization);
        lock_lease(&mut tx, &lease).await?;
        tx.commit().await?;
        Ok(Some(lease))
    }
    pub async fn heartbeat(&self, lease: &MergeLease, seconds: i32) -> Result<(), MergeStoreError> {
        if !(5..=300).contains(&seconds) {
            return Err(MergeStoreError::Invalid);
        }
        let mut tx = self.transaction().await?;
        lock_lease(&mut tx, lease).await?;
        let n=sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()+make_interval(secs=>$2),heartbeat_at=clock_timestamp() WHERE id=$1 AND state='RUNNING' AND lease_owner=$3 AND attempts=$4 AND leased_until>clock_timestamp()").bind(lease.job).bind(f64::from(seconds)).bind(lease.worker).bind(lease.attempt).execute(&mut *tx).await?.rows_affected();
        if n != 1 {
            return Err(MergeStoreError::LeaseLost);
        }
        tx.commit().await?;
        Ok(())
    }
    async fn mark_started(
        &self,
        lease: &MergeLease,
        expected_authority_digest: &str,
    ) -> Result<(), MergeStoreError> {
        let mut tx = self.transaction().await?;
        lock_proposal(&mut tx, lease).await?;
        lock_lease(&mut tx, lease).await?;
        let started: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1)")
                .bind(lease.operation)
                .fetch_one(&mut *tx)
                .await?;
        if started {
            return Err(MergeStoreError::Stale);
        }
        let mut capture = PgReviewReadiness::capture_in(
            &mut tx,
            lease.actor,
            lease.proposal,
            lease.snapshot,
            true,
            true,
        )
        .await?;
        trust_worker_verified_refs(&mut capture);
        if capture.report.evaluation.conclusion != ReadinessConclusion::Success
            || capture.report.fingerprint != lease.fingerprint
            || capture.report.head_sha != lease.head
            || capture.report.target_sha != lease.target
            || capture.report.configuration_version != lease.configuration_version
            || capture.report.policy_version != lease.policy_version
            || capture.authority_digest != expected_authority_digest
        {
            return Err(MergeStoreError::Stale);
        }
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_intents i JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=i.actor_id JOIN users u ON u.id=m.user_id JOIN organizations g ON g.id=i.organization_id WHERE i.operation_id=$1 AND p.state='MERGING' AND p.active_review_snapshot_id=i.snapshot_id AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND p.version=i.proposal_version AND p.review_configuration_version=i.configuration_version AND g.policy_version=i.policy_version AND r.current_main_sha=i.expected_target AND r.default_branch='main' AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE')").bind(lease.operation).fetch_one(&mut *tx).await?;
        if !current {
            return Err(MergeStoreError::Stale);
        }
        sqlx::query("INSERT INTO merge_writes(operation_id,expected_head,fence_worker,fence_attempt) VALUES($1,$2,$3,$4)").bind(lease.operation).bind(&lease.head).bind(lease.worker).bind(lease.attempt).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'MERGE_WRITE_STARTED',$4,$5,$6,'STARTED')").bind(Uuid::new_v4()).bind(lease.organization).bind(lease.actor).bind(lease.proposal).bind(&lease.head).bind(lease.operation).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE git_operations SET state='RUNNING',updated_at=clock_timestamp() WHERE id=$1",
        )
        .bind(lease.operation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
    async fn resolve(
        &self,
        lease: &MergeLease,
        disposition: &str,
        merge: Option<&CommitSha>,
        main: Option<&CommitSha>,
        code: &str,
    ) -> Result<(), MergeStoreError> {
        let mut tx = self.transaction().await?;
        lock_proposal(&mut tx, lease).await?;
        lock_lease(&mut tx, lease).await?;
        let started: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1)")
                .bind(lease.operation)
                .fetch_one(&mut *tx)
                .await?;
        if !started {
            return Err(MergeStoreError::LeaseLost);
        }
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO merge_results(operation_id,disposition,merge_commit_sha,observed_main_sha,request_hash,fence_worker,fence_attempt,audit_id,event_id) VALUES($1,$2,$3,$4,(SELECT request_hash FROM merge_intents WHERE operation_id=$1),$5,$6,$7,$8)").bind(lease.operation).bind(disposition).bind(merge.map(CommitSha::as_str)).bind(main.map(CommitSha::as_str)).bind(lease.worker).bind(lease.attempt).bind(audit).bind(event).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'MERGE_RESOLVED',$4,$5,$6,$7,$8)").bind(audit).bind(lease.organization).bind(lease.actor).bind(lease.proposal).bind(&lease.target).bind(main.map(CommitSha::as_str)).bind(lease.operation).bind(disposition).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'MERGE_RESOLVED',$3,jsonb_build_object('operation_id',$4,'disposition',$5,'merge_commit_sha',$6,'observed_main_sha',$7))").bind(event).bind(lease.organization).bind(lease.proposal).bind(lease.operation).bind(disposition).bind(merge.map(CommitSha::as_str)).bind(main.map(CommitSha::as_str)).execute(&mut *tx).await?;
        if disposition == "MERGED" {
            sqlx::query("UPDATE repositories SET current_main_sha=$2 WHERE id=$1")
                .bind(lease.repository)
                .bind(main.map(CommitSha::as_str))
                .execute(&mut *tx)
                .await?;
            let existing=sqlx::query_scalar::<_,Uuid>("SELECT job_id FROM search_index_snapshots WHERE repository_id=$1 AND snapshot_sha=$2 AND normalizer_version=1").bind(lease.repository).bind(main.map(CommitSha::as_str)).fetch_optional(&mut *tx).await?;
            if existing.is_none() {
                let index_job = Uuid::new_v4();
                let payload = json!({"repository_id":lease.repository,"snapshot_sha":main.map(CommitSha::as_str),"normalizer_version":1,"requested_by":lease.actor});
                sqlx::query("INSERT INTO jobs(id,organization_id,kind,payload) VALUES($1,$2,'INDEX_SNAPSHOT',$3)").bind(index_job).bind(lease.organization).bind(payload).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO search_index_snapshots(organization_id,repository_id,snapshot_sha,normalizer_version,job_id) VALUES($1,$2,$3,1,$4)").bind(lease.organization).bind(lease.repository).bind(main.map(CommitSha::as_str)).bind(index_job).execute(&mut *tx).await?;
            }
        }
        if disposition == "MERGED" {
            sqlx::query("UPDATE proposals SET state='MERGED',active_review_snapshot_id=NULL,version=version+1 WHERE id=$1").bind(lease.proposal).execute(&mut *tx).await?;
        } else {
            sqlx::query("UPDATE proposals SET state='IN_REVIEW',active_review_snapshot_id=NULL,version=version+1 WHERE id=$1").bind(lease.proposal).execute(&mut *tx).await?;
        }
        let outcome = if disposition == "MERGED" {
            "SUCCEEDED"
        } else {
            "FAILED"
        };
        sqlx::query("UPDATE jobs SET state=$2,lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('phase',$3::text,'merge_commit_sha',$4::text) WHERE id=$1 AND state='RUNNING' AND lease_owner=$5 AND attempts=$6 AND leased_until>clock_timestamp()").bind(lease.job).bind(outcome).bind(disposition).bind(merge.map(CommitSha::as_str)).bind(lease.worker).bind(lease.attempt).execute(&mut *tx).await?;
        sqlx::query("UPDATE git_operations SET state=$2,result_sha=$3,error_code=CASE WHEN $2='FAILED' THEN $4 ELSE NULL END,updated_at=clock_timestamp() WHERE id=$1").bind(lease.operation).bind(outcome).bind(merge.map(CommitSha::as_str)).bind(code).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM merge_repository_locks WHERE operation_id=$1")
            .bind(lease.operation)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
    async fn reject_before_write(
        &self,
        lease: &MergeLease,
        disposition: &str,
        code: &str,
    ) -> Result<(), MergeStoreError> {
        if !matches!(disposition, "NOT_MERGED" | "SUPERSEDED") {
            return Err(MergeStoreError::Invalid);
        }
        let mut tx = self.transaction().await?;
        lock_proposal(&mut tx, lease).await?;
        lock_lease(&mut tx, lease).await?;
        let started: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1)")
                .bind(lease.operation)
                .fetch_one(&mut *tx)
                .await?;
        if started {
            return Err(MergeStoreError::LeaseLost);
        }
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        let audit_result = "NOT_MERGED";
        let _ = disposition;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,operation_id,result) VALUES($1,$2,$3,'MERGE_RESOLVED',$4,$5,$6,$7)").bind(audit).bind(lease.organization).bind(lease.actor).bind(lease.proposal).bind(&lease.target).bind(lease.operation).bind(audit_result).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'MERGE_RESOLVED',$3,jsonb_build_object('operation_id',$4,'disposition',$5,'merge_commit_sha',NULL,'observed_main_sha',NULL))").bind(event).bind(lease.organization).bind(lease.proposal).bind(lease.operation).bind(lease.operation).bind(audit_result).execute(&mut *tx).await?;
        sqlx::query("UPDATE proposals SET state='IN_REVIEW',active_review_snapshot_id=NULL,version=version+1 WHERE id=$1").bind(lease.proposal).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM merge_repository_locks WHERE operation_id=$1")
            .bind(lease.operation)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE jobs SET state='FAILED',lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('phase',$2::text,'error_code',$3::text) WHERE id=$1").bind(lease.job).bind(disposition).bind(code).execute(&mut *tx).await?;
        sqlx::query("UPDATE git_operations SET state='FAILED',error_code=$2,updated_at=clock_timestamp() WHERE id=$1").bind(lease.operation).bind(code).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn defer(&self, lease: &MergeLease, code: &str) -> Result<(), MergeStoreError> {
        let mut tx = self.transaction().await?;
        lock_proposal(&mut tx, lease).await?;
        lock_lease(&mut tx, lease).await?;
        let started: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1)")
                .bind(lease.operation)
                .fetch_one(&mut *tx)
                .await?;
        let max: i32 = sqlx::query_scalar("SELECT max_attempts FROM jobs WHERE id=$1")
            .bind(lease.job)
            .fetch_one(&mut *tx)
            .await?;
        let retry = lease.attempt < max;
        if !started && !retry {
            let audit = Uuid::new_v4();
            let event = Uuid::new_v4();
            sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,operation_id,result) VALUES($1,$2,$3,'MERGE_RESOLVED',$4,$5,$6,'NOT_MERGED')").bind(audit).bind(lease.organization).bind(lease.actor).bind(lease.proposal).bind(&lease.target).bind(lease.operation).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'MERGE_RESOLVED',$3,jsonb_build_object('operation_id',$4,'disposition','NOT_MERGED','merge_commit_sha',NULL,'observed_main_sha',NULL))").bind(event).bind(lease.organization).bind(lease.proposal).bind(lease.operation).bind(lease.operation).execute(&mut *tx).await?;
            sqlx::query("UPDATE proposals SET state='IN_REVIEW',active_review_snapshot_id=NULL,version=version+1 WHERE id=$1").bind(lease.proposal).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM merge_repository_locks WHERE operation_id=$1")
                .bind(lease.operation)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE jobs SET state='FAILED',lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('phase','NOT_MERGED','error_code',$2::text) WHERE id=$1").bind(lease.job).bind(code).execute(&mut *tx).await?;
            sqlx::query("UPDATE git_operations SET state='FAILED',error_code=$2,updated_at=clock_timestamp() WHERE id=$1").bind(lease.operation).bind(code).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(());
        }
        let state = if started { "UNKNOWN" } else { "PENDING" };
        sqlx::query("UPDATE jobs SET state='QUEUED',lease_owner=NULL,leased_until=NULL,available_at=clock_timestamp()+make_interval(secs=>15),result=jsonb_build_object('phase',$2::text,'error_code',$3::text) WHERE id=$1").bind(lease.job).bind(if started{"RECONCILIATION_REQUIRED"}else{"RETRY_WAIT"}).bind(code).execute(&mut *tx).await?;
        sqlx::query("UPDATE git_operations SET state=$2,error_code=$3,updated_at=clock_timestamp() WHERE id=$1").bind(lease.operation).bind(state).bind(code).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn replay(
        &self,
        actor: Uuid,
        proposal: Uuid,
        snapshot: Uuid,
        request: &MergeRequest,
        request_hash: &str,
    ) -> Result<Option<MergeAccepted>, MergeStoreError> {
        let replay = sqlx::query_as::<_, Replay>(
            "SELECT i.proposal_id,i.snapshot_id,i.job_id,o.request_hash
             FROM git_operations o JOIN merge_intents i ON i.operation_id=o.id
             JOIN jobs j ON j.id=i.job_id AND j.operation_id=o.id
             JOIN memberships m ON m.organization_id=o.organization_id AND m.user_id=$1
             JOIN users u ON u.id=m.user_id
             WHERE o.actor_id=$1 AND o.kind='MERGE' AND o.idempotency_key=$2
               AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE'",
        )
        .bind(actor)
        .bind(request.request_id.to_string())
        .fetch_optional(&self.pool)
        .await?;
        let Some(replay) = replay else {
            return Ok(None);
        };
        if replay.proposal_id != proposal
            || replay.snapshot_id != snapshot
            || replay.request_hash != request_hash
        {
            return Err(MergeStoreError::IdempotencyMismatch);
        }
        Ok(Some(MergeAccepted {
            proposal_id: proposal,
            snapshot_id: snapshot,
            operation_id: sqlx::query_scalar(
                "SELECT operation_id FROM merge_intents WHERE job_id=$1",
            )
            .bind(replay.job_id)
            .fetch_one(&self.pool)
            .await?,
            job_id: replay.job_id,
            replayed: true,
        }))
    }

    async fn pr_binding(
        &self,
        proposal: Uuid,
        snapshot: Uuid,
        capture: &CapturedReadiness,
    ) -> Result<PrBinding, MergeStoreError> {
        let context = capture
            .context
            .as_ref()
            .ok_or(MergeStoreError::InvalidRecord)?;
        sqlx::query_as::<_, PrBinding>(
            "SELECT b.pr_number,b.provider_id FROM proposal_pull_requests b
             JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id
             JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
             JOIN proposal_pr_poll q ON q.proposal_id=p.id AND q.organization_id=p.organization_id
             JOIN proposal_pr_observations v ON v.id=q.last_observation AND v.proposal_id=p.id
               AND v.organization_id=p.organization_id AND v.repository_id=p.repository_id
             WHERE p.organization_id=$1 AND p.id=$2 AND p.repository_id=$3 AND p.branch=$4
               AND p.active_review_snapshot_id=$5 AND p.state='APPROVED'
               AND b.repository_id=p.repository_id AND b.branch=p.branch
               AND ltrim(r.remote_id,'0+')=$6 AND ltrim(r.installation_id,'0+')=$7
               AND q.worker IS NULL AND q.reason='OBSERVED'
               AND q.checked_at>clock_timestamp()-interval '90 seconds'
               AND q.scope=pr_lifecycle_scope(p.organization_id,p.id,p.repository_id)
               AND q.scope=v.scope AND q.fingerprint=v.fingerprint
               AND v.evidence->>'state'='OPEN' AND v.evidence->>'head_sha'=$8
               AND v.evidence->>'target_sha'=$9 AND v.evidence->>'draft'='false'",
        )
        .bind(context.organization)
        .bind(proposal)
        .bind(context.connection.repository)
        .bind(context.branch.as_str())
        .bind(snapshot)
        .bind(context.connection.remote_id.to_string())
        .bind(context.connection.installation_id.to_string())
        .bind(&capture.report.head_sha)
        .bind(&capture.report.target_sha)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(MergeStoreError::Stale)
    }

    async fn current_role(&self, actor: Uuid, proposal: Uuid) -> Result<Role, MergeStoreError> {
        let role: Option<String> = sqlx::query_scalar(
            "SELECT m.role FROM proposals p JOIN memberships m ON m.organization_id=p.organization_id
             AND m.user_id=$2 JOIN users u ON u.id=m.user_id
             WHERE p.id=$1 AND u.status='ACTIVE'",
        )
        .bind(proposal)
        .bind(actor)
        .fetch_optional(&self.pool)
        .await?;
        match role.as_deref() {
            Some("MAINTAINER") => Ok(Role::Maintainer),
            Some("ADMIN") => Ok(Role::Admin),
            Some(_) => Err(MergeStoreError::Forbidden),
            None => Err(MergeStoreError::NotFound),
        }
    }

    async fn reserve_locked(
        &self,
        target: MergeTarget,
        request: &MergeRequest,
        request_hash: &str,
        fresh: &CapturedReadiness,
        pr: &PrBinding,
    ) -> Result<MergeAccepted, MergeStoreError> {
        let MergeTarget {
            actor,
            proposal,
            snapshot,
        } = target;
        let context = fresh
            .context
            .as_ref()
            .ok_or(MergeStoreError::InvalidRecord)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL application_name='specspace-merge-admission'")
            .execute(&mut *tx)
            .await?;
        if sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(context.organization)
        .bind(proposal)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
        {
            return Err(MergeStoreError::NotFound);
        }
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(context.organization)
            .fetch_optional(&mut *tx)
            .await?;
        sqlx::query("SELECT id FROM repositories WHERE organization_id=$1 AND id=$2 FOR UPDATE")
            .bind(context.organization)
            .bind(context.connection.repository)
            .fetch_optional(&mut *tx)
            .await?;
        let locked =
            PgReviewReadiness::capture_in(&mut tx, actor, proposal, snapshot, true, true).await?;
        check_fingerprint(&locked, &request.expected_fingerprint)?;
        if !same_capture(fresh, &locked)
            || locked.report.evaluation.conclusion != ReadinessConclusion::Success
        {
            return Err(MergeStoreError::Stale);
        }
        let role = locked
            .context
            .as_ref()
            .ok_or(MergeStoreError::InvalidRecord)?;
        let is_maintainer: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
             WHERE m.organization_id=$1 AND m.user_id=$2 AND m.role IN ('MAINTAINER','ADMIN')
               AND u.status='ACTIVE')",
        )
        .bind(role.organization)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if !is_maintainer {
            return Err(MergeStoreError::Forbidden);
        }
        let operation = Uuid::new_v4();
        let job = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha) VALUES($1,$2,$3,$4,'MERGE',$5,$6,$7)")
            .bind(operation).bind(role.organization).bind(proposal).bind(actor)
            .bind(request.request_id.to_string()).bind(request_hash).bind(&locked.report.head_sha)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO jobs(id,organization_id,operation_id,kind,payload,max_attempts) VALUES($1,$2,$3,'MERGE_PROPOSAL',jsonb_build_object('operation_id',$3),12)")
            .bind(job).bind(role.organization).bind(operation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'MERGE_RESERVED',$4,$5,$6,$7,'QUEUED')")
            .bind(audit).bind(role.organization).bind(actor).bind(proposal)
            .bind(&locked.report.target_sha).bind(snapshot.to_string()).bind(operation)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'MERGE_RESERVED',$3,jsonb_build_object('operation_id',$4,'snapshot_id',$5,'job_id',$6))")
            .bind(event).bind(role.organization).bind(proposal).bind(operation).bind(snapshot).bind(job)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO merge_intents(operation_id,job_id,organization_id,proposal_id,repository_id,actor_id,snapshot_id,pr_number,provider_id,branch,remote_id,installation_id,expected_head,expected_target,merge_base_sha,proposal_version,configuration_version,policy_version,fingerprint,evidence_digest,authority_digest,request_hash,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24)")
            .bind(operation).bind(job).bind(role.organization).bind(proposal).bind(role.connection.repository)
            .bind(actor).bind(snapshot).bind(pr.pr_number).bind(&pr.provider_id).bind(role.branch.as_str())
            .bind(role.connection.remote_id.to_string()).bind(role.connection.installation_id.to_string())
            .bind(&locked.report.head_sha).bind(&locked.report.target_sha).bind(&locked.merge_base)
            .bind(role.version).bind(locked.report.configuration_version).bind(locked.report.policy_version)
            .bind(&locked.report.fingerprint).bind(&locked.evidence_digest).bind(&locked.authority_digest)
            .bind(request_hash).bind(audit).bind(event).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO merge_repository_locks(repository_id,organization_id,operation_id) VALUES($1,$2,$3)")
            .bind(role.connection.repository).bind(role.organization).bind(operation).execute(&mut *tx).await?;
        sqlx::query("UPDATE proposals SET state='MERGING' WHERE organization_id=$1 AND id=$2")
            .bind(role.organization)
            .bind(proposal)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(MergeAccepted {
            proposal_id: proposal,
            snapshot_id: snapshot,
            operation_id: operation,
            job_id: job,
            replayed: false,
        })
    }
}

async fn lock_proposal(
    tx: &mut Transaction<'_, Postgres>,
    lease: &MergeLease,
) -> Result<(), MergeStoreError> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(lease.organization)
    .bind(lease.proposal)
    .fetch_optional(&mut **tx)
    .await?;
    if found.is_none() {
        return Err(MergeStoreError::Stale);
    }
    Ok(())
}
async fn lock_lease(
    tx: &mut Transaction<'_, Postgres>,
    lease: &MergeLease,
) -> Result<(), MergeStoreError> {
    let found:Option<Uuid>=sqlx::query_scalar("SELECT j.id FROM jobs j JOIN merge_intents i ON i.job_id=j.id AND i.operation_id=j.operation_id JOIN git_operations o ON o.id=i.operation_id WHERE j.id=$1 AND j.kind='MERGE_PROPOSAL' AND j.state='RUNNING' AND j.lease_owner=$2 AND j.attempts=$3 AND j.leased_until>clock_timestamp() AND o.state IN ('PENDING','RUNNING','UNKNOWN') FOR UPDATE OF j,o").bind(lease.job).bind(lease.worker).bind(lease.attempt).fetch_optional(&mut **tx).await?;
    if found.is_none() {
        return Err(MergeStoreError::LeaseLost);
    }
    Ok(())
}

fn gate_facts(
    capture: &CapturedReadiness,
    role: Role,
    pr: &specspace_git_adapter::pull_requests::PullRequest,
    provider_id: u64,
    protection: &specspace_application::native_enforcement::NativeProtectionAssessment,
    required_checks: RequiredChecksConclusion,
) -> MergeGateFacts {
    let context = capture.context.as_ref();
    let ready = capture.report.evaluation.conclusion == ReadinessConclusion::Success;
    let no_threads = !capture
        .report
        .evaluation
        .issues
        .iter()
        .any(|issue| issue.gate == ReadinessGate::BlockingThreads);
    let no_questions = !capture
        .report
        .evaluation
        .issues
        .iter()
        .any(|issue| issue.gate == ReadinessGate::BlockingQuestions);
    let pr_owned = context.is_some_and(|context| {
        pr.id == provider_id
            && pr.repository_id == context.connection.remote_id
            && pr.branch == context.branch
            && pr.head.as_str() == capture.report.head_sha
            && pr.target.as_str() == capture.report.target_sha
            && pr.state == PullRequestState::Open
            && !pr.draft
    });
    MergeGateFacts {
        maintainer: matches!(role, Role::Maintainer | Role::Admin),
        approved_snapshot: ready && context.is_some_and(|c| c.state == "APPROVED"),
        active_reviewers: ready,
        no_blocking_threads: ready && no_threads,
        no_blocking_questions: ready && no_questions,
        required_checks_succeeded: required_checks == RequiredChecksConclusion::Success,
        target_matches_review: capture.report.provider_refs_verified,
        conflict_free: pr.mergeable == Some(true),
        pull_request_open_and_owned: pr_owned,
        native_protection_enforced: protection.fully_enforced() && protection.squash_configured,
    }
}

fn check_fingerprint(capture: &CapturedReadiness, expected: &str) -> Result<(), MergeStoreError> {
    if capture.report.fingerprint == expected {
        Ok(())
    } else {
        Err(MergeStoreError::Stale)
    }
}
/// The caller has already sampled exact live refs and checked the PR target.
/// Stored readiness deliberately marks provider evidence unverified; restore
/// that one gate only after the worker's live observations have succeeded.
fn trust_worker_verified_refs(capture: &mut CapturedReadiness) {
    capture.report.provider_refs_verified = true;
    capture.report.evaluation.issues.retain(|issue| {
        !((issue.gate == ReadinessGate::Evidence && issue.code == "PROVIDER_REFS_UNVERIFIED")
            || (issue.gate == ReadinessGate::ProposalState
                && issue.code == "PROPOSAL_NOT_REVIEWABLE"))
    });
    capture.report.evaluation.conclusion = if capture
        .report
        .evaluation
        .issues
        .iter()
        .any(|issue| issue.conclusion == ReadinessConclusion::Failure)
    {
        ReadinessConclusion::Failure
    } else if capture.report.evaluation.issues.is_empty() {
        ReadinessConclusion::Success
    } else {
        ReadinessConclusion::Pending
    };
}
fn same_capture(left: &CapturedReadiness, right: &CapturedReadiness) -> bool {
    left.context == right.context
        && left.authority_versions == right.authority_versions
        && left.app_id == right.app_id
        && left.merge_base == right.merge_base
        && left.evidence_digest == right.evidence_digest
        && left.authority_digest == right.authority_digest
        && left.report.fingerprint == right.report.fingerprint
        && left.report.head_sha == right.report.head_sha
        && left.report.target_sha == right.report.target_sha
        && left.report.policy_version == right.report.policy_version
        && left.report.configuration_version == right.report.configuration_version
}
fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
fn request_hash(actor: Uuid, proposal: Uuid, snapshot: Uuid, request: &MergeRequest) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&json!([
                "specspace-merge-request-v1",
                actor,
                proposal,
                snapshot,
                request.request_id,
                request.expected_fingerprint
            ]))
            .expect("merge request values serialize"),
        )
    )
}
