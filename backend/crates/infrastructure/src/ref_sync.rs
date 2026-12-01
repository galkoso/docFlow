//! Server-bound ref observation. No transaction spans provider IO; publication
//! owns a frozen, attempt-fenced lease and compares current proposal/configuration.
mod journal;
use specspace_application::{
    book::BookError,
    comparison_reader::{BoundProviderFactory, ComparisonReadError, RepositoryBinding},
};
use specspace_domain::BranchName;
use specspace_git_adapter::{CommitSha, GitError};
use sqlx::{FromRow, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum RefSyncWork {
    Idle,
    Unchanged(Uuid),
    Updated(Uuid, Uuid),
    Deferred(Uuid),
    Superseded(Uuid),
    LeaseLost(Uuid),
}
#[derive(Debug, PartialEq, Eq)]
pub enum RefSyncError {
    Unavailable,
}
impl From<sqlx::Error> for RefSyncError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
pub struct ProposalRefSynchronizer {
    pool: PgPool,
    source: Arc<dyn BoundProviderFactory>,
    worker: Uuid,
}
#[derive(FromRow)]
struct Lease {
    proposal_id: Uuid,
    organization_id: Uuid,
    repository_id: Uuid,
    worker: Uuid,
    attempt: i32,
    proposal_version: i64,
    repository_version: i64,
    remote_id: String,
    installation_id: String,
    branch: String,
    head_sha: String,
    target_sha: String,
    ref_state: String,
}
#[derive(PartialEq, Eq)]
enum RefSample {
    Known(Option<CommitSha>),
    Unknown,
}
impl RefSample {
    fn sha(&self) -> Option<&CommitSha> {
        match self {
            Self::Known(v) => v.as_ref(),
            Self::Unknown => None,
        }
    }
}
struct Samples {
    values: [RefSample; 4],
    failure: Option<ReadFailure>,
}
impl Samples {
    fn state(&self) -> &'static str {
        let s = &self.values;
        if s.iter().any(|v| matches!(v, RefSample::Unknown)) {
            "UNCONFIRMED"
        } else if s[0] != s[2] || s[1] != s[3] {
            "MOVING"
        } else {
            match (s[0].sha(), s[1].sha()) {
                (None, None) => "BOTH_MISSING",
                (None, _) => "HEAD_MISSING",
                (_, None) => "TARGET_MISSING",
                _ => "SYNCED",
            }
        }
    }
    fn values(&self) -> serde_json::Value {
        // null is a verified missing ref; false is an unavailable/unobserved read.
        serde_json::Value::Array(
            self.values
                .iter()
                .map(|v| match v {
                    RefSample::Known(v) => serde_json::json!(v.as_ref().map(CommitSha::as_str)),
                    RefSample::Unknown => serde_json::json!(false),
                })
                .collect(),
        )
    }
    fn drift(&self, lease: &Lease) -> bool {
        self.values.iter().enumerate().any(|(i, v)| match v {
            RefSample::Known(None) => true,
            RefSample::Known(Some(sha)) => {
                sha.as_str()
                    != if i % 2 == 0 {
                        &lease.head_sha
                    } else {
                        &lease.target_sha
                    }
            }
            RefSample::Unknown => false,
        })
    }
}
struct ReadFailure {
    reason: &'static str,
    delay: u32,
    cooldown: bool,
}
impl ReadFailure {
    fn provider(error: GitError) -> Self {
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
            _ => Self {
                reason: "PROVIDER_UNAVAILABLE",
                delay: 30,
                cooldown: false,
            },
        }
    }
    fn connection(error: ComparisonReadError) -> Self {
        match error {
            ComparisonReadError::Provider(e)
            | ComparisonReadError::Source(BookError::Provider(e)) => Self::provider(e),
            ComparisonReadError::ContextChanged | ComparisonReadError::InvalidConfiguration => {
                Self {
                    reason: "CONFIGURATION_CHANGED",
                    delay: 300,
                    cooldown: false,
                }
            }
            _ => Self {
                reason: "PROVIDER_UNAVAILABLE",
                delay: 30,
                cooldown: false,
            },
        }
    }
}
impl ProposalRefSynchronizer {
    pub fn new(pool: PgPool, source: Arc<dyn BoundProviderFactory>) -> Self {
        Self {
            pool,
            source,
            worker: Uuid::new_v4(),
        }
    }
    pub async fn run_once(&self) -> Result<RefSyncWork, RefSyncError> {
        let Some(lease) = journal::claim(&self.pool, self.worker).await? else {
            return Ok(RefSyncWork::Idle);
        };
        let samples = tokio::time::timeout(Duration::from_secs(35), self.observe(&lease))
            .await
            .unwrap_or(Err(ReadFailure {
                reason: "TIMED_OUT",
                delay: 30,
                cooldown: false,
            }));
        match samples {
            Ok(samples) => journal::publish(&self.pool, &lease, samples).await,
            Err(error) => journal::defer(&self.pool, &lease, error).await,
        }
    }
    async fn observe(&self, lease: &Lease) -> Result<Samples, ReadFailure> {
        let invalid = || ReadFailure {
            reason: "CONFIGURATION_CHANGED",
            delay: 300,
            cooldown: false,
        };
        let number = |v: &str| v.parse::<u64>().ok().filter(|v| *v > 0).ok_or_else(invalid);
        let binding = RepositoryBinding {
            repository: lease.repository_id,
            remote_id: number(&lease.remote_id)?,
            installation_id: number(&lease.installation_id)?,
        };
        let branch = BranchName::parse(&lease.branch).map_err(|_| invalid())?;
        let provider = tokio::time::timeout(
            Duration::from_secs(10),
            self.source.provider_bound(&binding),
        )
        .await
        .map_err(|_| ReadFailure {
            reason: "TIMED_OUT",
            delay: 30,
            cooldown: false,
        })?
        .map_err(ReadFailure::connection)?;
        let mut samples = Samples {
            values: std::array::from_fn(|_| RefSample::Unknown),
            failure: None,
        };
        for offset in [0, 2] {
            let (h, t) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(10), provider.branch_head(&branch)),
                tokio::time::timeout(Duration::from_secs(10), provider.main_head()),
            );
            for (index, result) in [h, t].into_iter().enumerate() {
                samples.values[offset + index] = match result {
                    Ok(Ok(sha)) => RefSample::Known(Some(sha)),
                    Ok(Err(GitError::BranchMissing)) => RefSample::Known(None),
                    error => {
                        let error = match error {
                            Ok(Err(e)) => ReadFailure::provider(e),
                            Err(_) => ReadFailure {
                                reason: "TIMED_OUT",
                                delay: 30,
                                cooldown: false,
                            },
                            Ok(Ok(_)) => unreachable!("successful read is handled above"),
                        };
                        if samples.failure.as_ref().is_none_or(|old| {
                            error.cooldown && (!old.cooldown || error.delay > old.delay)
                        }) {
                            samples.failure = Some(error);
                        }
                        RefSample::Unknown
                    }
                };
            }
            if samples.failure.is_some() {
                if samples.drift(lease) {
                    return Ok(samples);
                }
                return Err(samples
                    .failure
                    .take()
                    .expect("read failure was just observed"));
            }
        }
        Ok(samples)
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let result = tokio::select! {biased;_=stop.wait_for(|s|*s)=>break,v=tokio::time::timeout(Duration::from_secs(60),self.run_once())=>v};
            // Drain due proposals promptly; each completed observation schedules
            // its next poll five minutes out. Idle/error loops remain bounded.
            let delay = match &result {
                Ok(Ok(RefSyncWork::Idle | RefSyncWork::LeaseLost(_))) | Ok(Err(_)) | Err(_) => {
                    Duration::from_secs(2)
                }
                _ => Duration::ZERO,
            };
            match result {
                Ok(Ok(RefSyncWork::Idle)) => {}
                Ok(Ok(work)) => tracing::info!(?work, "proposal refs observed"),
                Ok(Err(error)) => {
                    tracing::warn!(?error, "proposal ref synchronization unavailable")
                }
                Err(_) => tracing::warn!("proposal ref synchronization timed out"),
            }
            tokio::select! {_=stop.wait_for(|s|*s)=>break,_=tokio::time::sleep(delay)=>{}}
        }
    }
}
