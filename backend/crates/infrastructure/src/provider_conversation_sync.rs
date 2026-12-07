//! Imports provider-originated PR comments as informational records. They are
//! deliberately isolated from site discussion revisions, review decisions and
//! the outbox used to publish site-authored comments.
use crate::discussion_provider_sync::DiscussionProviderSyncError;
use specspace_application::{
    comparison_reader::RepositoryBinding, pr_conversations::PrConversationProviderFactory,
};
use specspace_domain::BranchName;
use specspace_git_adapter::pull_requests::{
    MAX_PR_PAGES, PullRequestComment, PullRequestNumber, PullRequestPage, PullRequestScope,
};
use sqlx::{FromRow, PgPool};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

const PAGE_SIZE: u8 = 100;
const OUTBOX_MARKER: &str = "<!-- specspace-outbox:";

#[derive(Debug, PartialEq, Eq)]
pub enum ProviderConversationSyncWork {
    Idle,
    Synced(Uuid, usize),
    Deferred(Uuid),
    LeaseLost(Uuid),
}

#[derive(FromRow)]
struct Lease {
    proposal_id: Uuid,
    repository_id: Uuid,
    remote_id: String,
    installation_id: String,
    branch: String,
    pr_number: i64,
    worker: Uuid,
    attempt: i32,
}

pub struct ProviderConversationSync {
    pool: PgPool,
    source: Arc<dyn PrConversationProviderFactory>,
    worker: Uuid,
}

impl ProviderConversationSync {
    pub fn new(pool: PgPool, source: Arc<dyn PrConversationProviderFactory>) -> Self {
        Self {
            pool,
            source,
            worker: Uuid::new_v4(),
        }
    }

    pub async fn run_once(
        &self,
    ) -> Result<ProviderConversationSyncWork, DiscussionProviderSyncError> {
        let Some(lease) = self.claim().await? else {
            return Ok(ProviderConversationSyncWork::Idle);
        };
        let proposal = lease.proposal_id;
        match self.fetch_and_store(&lease).await {
            Ok(count) => {
                if self.complete(&lease).await? {
                    Ok(ProviderConversationSyncWork::Synced(proposal, count))
                } else {
                    Ok(ProviderConversationSyncWork::LeaseLost(proposal))
                }
            }
            Err(()) => {
                self.defer(&lease).await?;
                Ok(ProviderConversationSyncWork::Deferred(proposal))
            }
        }
    }

    async fn fetch_and_store(&self, lease: &Lease) -> Result<usize, ()> {
        let remote_id = lease.remote_id.parse().map_err(|_| ())?;
        let installation_id = lease.installation_id.parse().map_err(|_| ())?;
        let binding = RepositoryBinding {
            repository: lease.repository_id,
            remote_id,
            installation_id,
        };
        let provider = self
            .source
            .pr_conversation_provider_bound(&binding)
            .await
            .map_err(|_| ())?;
        let branch = BranchName::parse(lease.branch.clone()).map_err(|_| ())?;
        let scope = PullRequestScope::new(remote_id, branch).map_err(|_| ())?;
        let number = PullRequestNumber::new(lease.pr_number as u64).map_err(|_| ())?;
        let mut total = 0;
        for page_number in 1..=MAX_PR_PAGES {
            let page = PullRequestPage::new(page_number, PAGE_SIZE).map_err(|_| ())?;
            let listing = tokio::time::timeout(
                Duration::from_secs(25),
                provider.pull_request_comments(&scope, number, page),
            )
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
            if listing.items.len() > PAGE_SIZE as usize {
                return Err(());
            }
            let next = listing.next.is_some();
            let comments = listing
                .items
                .into_iter()
                .filter(|comment| !is_site_comment(comment))
                .collect::<Vec<_>>();
            total += comments.len();
            self.store_page(lease.proposal_id, comments)
                .await
                .map_err(|_| ())?;
            if !next {
                return Ok(total);
            }
            if page_number == MAX_PR_PAGES {
                return Err(());
            }
        }
        Err(())
    }

    async fn store_page(
        &self,
        proposal: Uuid,
        comments: Vec<PullRequestComment>,
    ) -> Result<(), sqlx::Error> {
        if comments.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for comment in comments {
            let id = i64::try_from(comment.id)
                .map_err(|_| sqlx::Error::Protocol("provider comment id overflow".into()))?;
            sqlx::query("INSERT INTO provider_conversation_comments(proposal_id,provider_comment_id,provider_comment_node_id,author,body,created_at,provider_updated_at) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(proposal_id,provider_comment_id) DO UPDATE SET provider_comment_node_id=EXCLUDED.provider_comment_node_id,author=EXCLUDED.author,body=EXCLUDED.body,provider_updated_at=EXCLUDED.provider_updated_at,last_seen_at=clock_timestamp() WHERE provider_conversation_comments.provider_updated_at<=EXCLUDED.provider_updated_at")
                .bind(proposal).bind(id).bind(comment.node_id).bind(comment.author).bind(comment.body)
                .bind(comment.created_at).bind(comment.updated_at).execute(&mut *tx).await?;
        }
        tx.commit().await
    }

    async fn claim(&self) -> Result<Option<Lease>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO provider_conversation_sync(proposal_id) SELECT proposal_id FROM proposal_pull_requests ON CONFLICT DO NOTHING")
            .execute(&mut *tx).await?;
        let candidate: Option<Lease> = sqlx::query_as("SELECT b.proposal_id,b.repository_id,b.remote_id,b.installation_id,b.branch,b.pr_number,$1 AS worker,s.attempts+1 AS attempt FROM provider_conversation_sync s JOIN proposal_pull_requests b USING(proposal_id) WHERE (s.state='WAITING' AND s.next_at<=clock_timestamp()) OR (s.state='RUNNING' AND s.leased_until<=clock_timestamp()) ORDER BY s.next_at,b.proposal_id FOR UPDATE OF s SKIP LOCKED LIMIT 1")
            .bind(self.worker).fetch_optional(&mut *tx).await?;
        let Some(lease) = candidate else {
            tx.commit().await?;
            return Ok(None);
        };
        sqlx::query("UPDATE provider_conversation_sync SET state='RUNNING',attempts=$2,lease_owner=$3,leased_until=clock_timestamp()+interval '90 seconds',updated_at=clock_timestamp() WHERE proposal_id=$1")
            .bind(lease.proposal_id).bind(lease.attempt).bind(self.worker).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(lease))
    }

    async fn complete(&self, lease: &Lease) -> Result<bool, sqlx::Error> {
        let count = sqlx::query("UPDATE provider_conversation_sync SET state='WAITING',lease_owner=NULL,leased_until=NULL,next_at=clock_timestamp()+interval '60 seconds',synced_at=clock_timestamp(),last_error=NULL,updated_at=clock_timestamp() WHERE proposal_id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$3 AND leased_until>clock_timestamp()")
            .bind(lease.proposal_id).bind(lease.worker).bind(lease.attempt).execute(&self.pool).await?.rows_affected();
        Ok(count == 1)
    }

    async fn defer(&self, lease: &Lease) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE provider_conversation_sync SET state='WAITING',lease_owner=NULL,leased_until=NULL,next_at=clock_timestamp()+make_interval(secs=>least(900,30*attempts)),last_error='PROVIDER_UNAVAILABLE',updated_at=clock_timestamp() WHERE proposal_id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$3 AND leased_until>clock_timestamp()")
            .bind(lease.proposal_id).bind(lease.worker).bind(lease.attempt).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn run(self, mut stopped: watch::Receiver<bool>) {
        loop {
            if *stopped.borrow() {
                break;
            }
            if let Err(error) = self.run_once().await {
                tracing::error!(error=?error,"provider conversation importer failed");
            }
            tokio::select! { _ = tokio::time::sleep(Duration::from_millis(500)) => {}, changed=stopped.changed()=>if changed.is_err(){break} }
        }
    }
}

fn is_site_comment(comment: &PullRequestComment) -> bool {
    comment.body.contains(OUTBOX_MARKER)
}
