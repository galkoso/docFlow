//! Fenced delivery of site-authored discussion comments to the linked PR.
//! Provider replies use separate provenance storage and never enter this path.
use specspace_application::{
    comparison_reader::RepositoryBinding, pr_conversations::PrConversationProviderFactory,
};
use specspace_domain::BranchName;
use specspace_git_adapter::pull_requests::{
    PullRequestCommentContent, PullRequestError, PullRequestNumber, PullRequestScope,
};
use sqlx::{FromRow, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum DiscussionProviderSyncWork {
    Idle,
    Delivered(Uuid),
    Deferred(Uuid),
    LeaseLost(Uuid),
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiscussionProviderSyncError {
    Unavailable,
}
impl From<sqlx::Error> for DiscussionProviderSyncError {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(error=?error, "discussion provider dispatch database error");
        Self::Unavailable
    }
}

#[derive(FromRow)]
struct Lease {
    event_id: Uuid,
    organization_id: Uuid,
    thread_id: Uuid,
    actor_id: Uuid,
    repository_id: Uuid,
    remote_id: String,
    installation_id: String,
    branch: String,
    pr_number: i64,
    body: String,
    worker: Uuid,
    attempt: i32,
}
#[derive(FromRow)]
struct Candidate {
    event_id: Uuid,
    organization_id: Uuid,
    proposal_id: Uuid,
    thread_id: Uuid,
    revision_id: Uuid,
    actor_id: Uuid,
    repository_id: Uuid,
    remote_id: String,
    installation_id: String,
    branch: String,
    pr_number: i64,
    body: String,
    attempts: i32,
}

pub struct DiscussionProviderSync {
    pool: PgPool,
    source: Arc<dyn PrConversationProviderFactory>,
    worker: Uuid,
}

impl DiscussionProviderSync {
    pub fn new(pool: PgPool, source: Arc<dyn PrConversationProviderFactory>) -> Self {
        Self {
            pool,
            source,
            worker: Uuid::new_v4(),
        }
    }

    pub async fn run_once(
        &self,
    ) -> Result<DiscussionProviderSyncWork, DiscussionProviderSyncError> {
        let Some(lease) = self.claim().await? else {
            return Ok(DiscussionProviderSyncWork::Idle);
        };
        let event = lease.event_id;
        let result = self.deliver(&lease).await;
        match result {
            Ok(comment) => match self.complete(&lease, comment.id, &comment.node_id).await? {
                true => Ok(DiscussionProviderSyncWork::Delivered(event)),
                false => Ok(DiscussionProviderSyncWork::LeaseLost(event)),
            },
            Err(delay) => {
                self.defer(&lease, delay).await?;
                Ok(DiscussionProviderSyncWork::Deferred(event))
            }
        }
    }

    async fn deliver(
        &self,
        lease: &Lease,
    ) -> Result<specspace_git_adapter::pull_requests::PullRequestComment, u32> {
        let remote_id = lease.remote_id.parse().map_err(|_| 30u32)?;
        let installation_id = lease.installation_id.parse().map_err(|_| 30u32)?;
        let binding = RepositoryBinding {
            repository: lease.repository_id,
            remote_id,
            installation_id,
        };
        let provider = self
            .source
            .pr_conversation_provider_bound(&binding)
            .await
            .map_err(|_| 30u32)?;
        let branch = BranchName::parse(lease.branch.clone()).map_err(|_| 30u32)?;
        let scope = PullRequestScope::new(remote_id, branch).map_err(|_| 30u32)?;
        let number = PullRequestNumber::new(lease.pr_number as u64).map_err(|_| 30u32)?;
        let content = PullRequestCommentContent::new(lease.event_id, lease.body.clone())
            .map_err(|_| 30u32)?;
        match tokio::time::timeout(
            Duration::from_secs(25),
            provider.create_pull_request_comment(&scope, number, &content),
        )
        .await
        {
            Ok(Ok(comment)) => {
                if comment.body != format!("{}\n\n{}", lease.body, content.marker()) {
                    return Err(30);
                }
                Ok(comment)
            }
            Ok(Err(PullRequestError::Provider(specspace_git_adapter::GitError::RateLimited {
                retry_after_seconds,
            }))) => Err(retry_delay(retry_after_seconds.unwrap_or(30))),
            Ok(Err(PullRequestError::Provider(
                specspace_git_adapter::GitError::ResultUnknownWithRetryAfter {
                    retry_after_seconds,
                },
            ))) => Err(retry_delay(retry_after_seconds)),
            Ok(Err(_)) | Err(_) => Err(30),
        }
    }

    async fn claim(&self) -> Result<Option<Lease>, DiscussionProviderSyncError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        let candidate: Option<Candidate> = sqlx::query_as(
            "SELECT e.id AS event_id,e.organization_id,e.entity_id AS proposal_id,d.thread_id,d.id AS revision_id,d.actor_id,t.repository_id,t.remote_id,t.installation_id,t.branch,b.pr_number,d.body,coalesce(x.attempts,0) AS attempts FROM outbox e JOIN discussion_revisions d ON d.event_id=e.id JOIN discussion_threads t ON t.id=d.thread_id AND t.organization_id=d.organization_id AND t.proposal_id=d.proposal_id JOIN proposal_pull_requests b ON b.proposal_id=d.proposal_id AND b.organization_id=d.organization_id AND b.repository_id=t.repository_id AND b.branch=t.branch LEFT JOIN discussion_provider_dispatch x ON x.event_id=e.id WHERE e.event_type='DISCUSSION_CHANGED' AND d.kind IN ('OPEN','REPLY') AND d.body IS NOT NULL AND (x.event_id IS NULL OR (x.state='WAITING' AND x.next_at<=clock_timestamp()) OR (x.state='RUNNING' AND x.leased_until<=clock_timestamp())) ORDER BY coalesce(x.next_at,x.leased_until,e.created_at),e.created_at,e.id FOR UPDATE OF e SKIP LOCKED LIMIT 1",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(candidate) = candidate else {
            tx.commit().await?;
            return Ok(None);
        };
        let Candidate {
            event_id,
            organization_id,
            proposal_id,
            thread_id,
            revision_id,
            actor_id,
            repository_id,
            remote_id,
            installation_id,
            branch,
            pr_number,
            body,
            attempts: prior_attempt,
        } = candidate;
        let attempt = prior_attempt
            .checked_add(1)
            .filter(|attempt| *attempt > 0)
            .ok_or(DiscussionProviderSyncError::Unavailable)?;
        if prior_attempt == 0 {
            sqlx::query("INSERT INTO discussion_provider_dispatch(event_id,organization_id,proposal_id,thread_id,revision_id,state,reason,attempts,lease_owner,leased_until) VALUES($1,$2,$3,$4,$5,'RUNNING','CLAIMED',$6,$7,clock_timestamp()+interval '90 seconds')")
                .bind(event_id).bind(organization_id).bind(proposal_id).bind(thread_id).bind(revision_id).bind(attempt).bind(self.worker)
                .execute(&mut *tx).await?;
        } else {
            sqlx::query("UPDATE discussion_provider_dispatch SET state='WAITING',reason='RETRY',lease_owner=NULL,leased_until=NULL,next_at=clock_timestamp() WHERE event_id=$1 AND state='RUNNING' AND leased_until<=clock_timestamp()")
                .bind(event_id).execute(&mut *tx).await?;
            sqlx::query("UPDATE discussion_provider_dispatch SET state='RUNNING',reason='CLAIMED',attempts=$2,lease_owner=$3,leased_until=clock_timestamp()+interval '90 seconds',next_at=clock_timestamp() WHERE event_id=$1")
                .bind(event_id).bind(attempt).bind(self.worker).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(Some(Lease {
            event_id,
            organization_id,
            thread_id,
            actor_id,
            repository_id,
            remote_id,
            installation_id,
            branch,
            pr_number,
            body,
            worker: self.worker,
            attempt,
        }))
    }

    async fn complete(
        &self,
        lease: &Lease,
        comment_id: u64,
        node_id: &str,
    ) -> Result<bool, DiscussionProviderSyncError> {
        let mut tx = self.pool.begin().await?;
        let changed = sqlx::query("UPDATE discussion_provider_dispatch SET state='DELIVERED',reason='DELIVERED',lease_owner=NULL,leased_until=NULL,provider_comment_id=$3,provider_comment_node_id=$4,last_error=NULL,updated_at=clock_timestamp() WHERE event_id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$5 AND leased_until>clock_timestamp()")
            .bind(lease.event_id).bind(lease.worker).bind(i64::try_from(comment_id).map_err(|_| DiscussionProviderSyncError::Unavailable)?).bind(node_id).bind(lease.attempt)
            .execute(&mut *tx).await?.rows_affected();
        if changed == 1 {
            sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,result) VALUES($1,$2,$3,'DISCUSSION_PROVIDER_DELIVERED',$4,$5,'DELIVERED')")
                .bind(Uuid::new_v4()).bind(lease.organization_id).bind(lease.actor_id).bind(lease.thread_id).bind(comment_id.to_string())
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(changed == 1)
    }

    async fn defer(&self, lease: &Lease, delay: u32) -> Result<(), DiscussionProviderSyncError> {
        sqlx::query("UPDATE discussion_provider_dispatch SET state='WAITING',reason='RETRY',lease_owner=NULL,leased_until=NULL,next_at=clock_timestamp()+make_interval(secs=>$4),last_error='PROVIDER_UNAVAILABLE',updated_at=clock_timestamp() WHERE event_id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$3 AND leased_until>clock_timestamp()")
            .bind(lease.event_id).bind(lease.worker).bind(lease.attempt).bind(i32::try_from(delay).unwrap_or(i32::MAX))
            .execute(&self.pool).await?;
        Ok(())
    }

    pub async fn run(self, mut stopped: watch::Receiver<bool>) {
        loop {
            if *stopped.borrow() {
                break;
            }
            if let Err(error) = self.run_once().await {
                tracing::error!(error=?error,"discussion provider dispatcher failed");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {},
                changed = stopped.changed() => if changed.is_err() || *stopped.borrow() { break }
            }
        }
    }
}

fn retry_delay(seconds: u64) -> u32 {
    seconds.clamp(1, i32::MAX as u64) as u32
}
