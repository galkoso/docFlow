//! Project only current durable provider facts. No provider writes or approval
//! authority; uncertain content operations retain their existing recovery lane.
use super::PrLifecycleError;
use sqlx::PgPool;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum ProviderWorkflowWork {
    Idle,
    Applied { proposal: Uuid, transition: Uuid },
}
pub struct ProviderWorkflowDispatcher {
    pool: PgPool,
}
impl ProviderWorkflowDispatcher {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn run_once(&self) -> Result<ProviderWorkflowWork, PrLifecycleError> {
        let mut tx = super::journal::transaction(&self.pool).await?;
        let proposal:Option<Uuid>=sqlx::query_scalar("SELECT p.id FROM proposals p JOIN proposal_pr_poll q ON q.proposal_id=p.id WHERE provider_workflow_source(p.organization_id,p.id) IS NOT NULL ORDER BY q.checked_at,p.id FOR UPDATE OF p SKIP LOCKED LIMIT 1")
            .fetch_optional(&mut *tx).await?;
        let Some(proposal) = proposal else {
            tx.commit().await?;
            return Ok(ProviderWorkflowWork::Idle);
        };
        let (transition, audit, event) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        // The insert trigger locks/rederives the source and stamps both frames;
        // neither a client nor this dispatcher supplies resulting state or SHAs.
        // SELECT FOR UPDATE can follow a concurrently updated tuple while a
        // function in its selection predicate still sees the statement's old
        // snapshot. Recheck in a new statement under our proposal lock; another
        // dispatcher may already have applied the only eligible observation.
        let inserted=sqlx::query("INSERT INTO provider_workflow_transitions(id,organization_id,proposal_id,repository_id,observation_id,audit_id,event_id) SELECT $2,p.organization_id,p.id,p.repository_id,provider_workflow_source(p.organization_id,p.id),$3,$4 FROM proposals p WHERE p.id=$1 AND provider_workflow_source(p.organization_id,p.id) IS NOT NULL")
            .bind(proposal).bind(transition).bind(audit).bind(event).execute(&mut *tx).await?.rows_affected();
        if inserted == 0 {
            tx.commit().await?;
            return Ok(ProviderWorkflowWork::Idle);
        }
        sqlx::query("UPDATE proposals p SET state=t.after_frame->>'state',head_sha=t.after_frame->>'head_sha',target_sha=t.after_frame->>'target_sha',version=(t.after_frame->>'version')::bigint,provider_review_blocked=(t.after_frame->>'blocked')::boolean,active_review_snapshot_id=NULL,last_provider_transition_id=t.id,updated_at=clock_timestamp() FROM provider_workflow_transitions t WHERE t.id=$1 AND p.id=t.proposal_id AND p.organization_id=t.organization_id")
            .bind(transition).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,action,entity_id,before_ref,after_ref,result) SELECT audit_id,organization_id,'PROVIDER_WORKFLOW_APPLIED',proposal_id,before_frame->>'head_sha',after_frame->>'head_sha',kind FROM provider_workflow_transitions WHERE id=$1")
            .bind(transition).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) SELECT event_id,organization_id,'PROVIDER_WORKFLOW_APPLIED',proposal_id,jsonb_build_object('transition_id',id,'observation_id',observation_id,'kind',kind,'from_state',before_frame->>'state','to_state',after_frame->>'state','prior_version',before_frame->'version','applied_version',after_frame->'version','origin','GITHUB_EXTERNAL') FROM provider_workflow_transitions WHERE id=$1")
            .bind(transition).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(ProviderWorkflowWork::Applied {
            proposal,
            transition,
        })
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let result = tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=>break,
                result=tokio::time::timeout(Duration::from_secs(30),self.run_once())=>result,
            };
            let delay = match &result {
                Ok(Ok(ProviderWorkflowWork::Applied { .. })) => Duration::ZERO,
                _ => Duration::from_secs(2),
            };
            match result {
                Ok(Ok(ProviderWorkflowWork::Idle)) => {}
                Ok(Ok(work)) => tracing::info!(?work, "provider workflow applied"),
                Ok(Err(_)) => tracing::warn!("provider workflow unavailable"),
                Err(_) => tracing::warn!("provider workflow timed out"),
            }
            tokio::select! {_=stop.wait_for(|v|*v)=>break,_=tokio::time::sleep(delay)=>{}}
        }
    }
}
