//! Local durable facts are polled independently of human publication events.
//! Selection grants no authority: admission rederives and journals its proof.
use super::*;
use std::time::Duration;
use tokio::sync::watch;

#[derive(Debug, PartialEq, Eq)]
pub enum CheckRevocationWork {
    Idle,
    Enqueued {
        target: Uuid,
        operation: Uuid,
        job: Uuid,
    },
    Deferred(Uuid),
}
pub struct ReviewCheckRevocationDispatcher {
    journal: Arc<PgReviewChecks>,
}
impl ReviewCheckRevocationDispatcher {
    pub fn new(journal: Arc<PgReviewChecks>) -> Self {
        Self { journal }
    }
    pub async fn run_once(&self) -> Result<CheckRevocationWork, CheckStoreError> {
        let mut tx = self.journal.transaction().await?;
        let candidate: Option<Uuid> = sqlx::query_scalar(CANDIDATE)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        let Some(target) = candidate else {
            return Ok(CheckRevocationWork::Idle);
        };
        // There is no provider IO or separately leased side effect here. A crash
        // or concurrent poll may repeat admission; the permanent target proof
        // makes that repetition return the same job without another reservation.
        let (reason, delay) = match self.journal.revoke_stale(target).await {
            Ok(Some(receipt)) => {
                return Ok(CheckRevocationWork::Enqueued {
                    target,
                    operation: receipt.operation_id(),
                    job: receipt.job_id,
                });
            }
            Ok(None) => ("UNCHANGED", 5),
            Err(CheckStoreError::Busy) => ("BUSY", 5),
            Err(CheckStoreError::Quota) => ("QUOTA", 60),
            Err(CheckStoreError::Cooldown(seconds)) => ("COOLDOWN", seconds.max(1)),
            Err(CheckStoreError::Stale) => ("STALE", 60),
            Err(CheckStoreError::Unavailable) => ("UNAVAILABLE", 30),
            Err(_) => ("INVALID_RECORD", 300),
        };
        let mut tx = self.journal.transaction().await?;
        sqlx::query("INSERT INTO review_check_revocation_backoff(target_operation,reason,until_at) VALUES($1,$2,clock_timestamp()+make_interval(secs=>$3)) ON CONFLICT(target_operation) DO UPDATE SET reason=excluded.reason,until_at=greatest(review_check_revocation_backoff.until_at,excluded.until_at),updated_at=clock_timestamp()")
            .bind(target).bind(reason).bind(f64::from(delay)).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(CheckRevocationWork::Deferred(target))
    }
    pub async fn run(&self, mut stop: watch::Receiver<bool>) {
        loop {
            if *stop.borrow() {
                break;
            }
            let result = tokio::select! {
                biased;
                _=stop.wait_for(|s|*s)=>break,
                result=tokio::time::timeout(Duration::from_secs(45),self.run_once())=>result,
            };
            match result {
                Ok(Ok(CheckRevocationWork::Idle)) => {}
                Ok(Ok(work)) => tracing::info!(?work, "review check revocation processed"),
                Ok(Err(error)) => {
                    tracing::warn!(?error, "review check revocation dispatch unavailable")
                }
                Err(_) => tracing::warn!("review check revocation dispatch timed out"),
            }
            tokio::select! {
                _=stop.wait_for(|s|*s)=>break,
                _=tokio::time::sleep(Duration::from_secs(2))=>{},
            }
        }
    }
}

// Skip occupied lanes, cooldowns, full organizations, already proved revocations
// and recorded failures before deriving negative facts. This lets other proposals
// and organizations progress without displacing started or uncertain work.
const CANDIDATE: &str = r#"
SELECT i.operation_id FROM review_check_intents i
JOIN git_operations o ON o.id=i.operation_id AND o.organization_id=i.organization_id
JOIN review_check_runs b ON b.operation_id=i.operation_id
JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id
LEFT JOIN review_check_revocation_backoff d ON d.target_operation=i.operation_id
WHERE i.purpose='EVALUATION' AND i.result IN ('PENDING','SUCCESS') AND o.state='SUCCEEDED'
 AND r.provider='GITHUB' AND r.default_branch='main' AND r.check_app_id=i.app_id
 AND ltrim(r.remote_id,'0+')=i.remote_id::text AND ltrim(r.installation_id,'0+')=i.installation_id::text
 AND (d.target_operation IS NULL OR d.until_at<=clock_timestamp())
 AND NOT EXISTS(SELECT 1 FROM review_check_revocations v WHERE v.target_operation=i.operation_id)
 AND NOT EXISTS(SELECT 1 FROM review_check_results f WHERE f.check_operation=i.operation_id AND f.result='FAILURE')
 AND NOT EXISTS(SELECT 1 FROM git_operations a WHERE a.organization_id=i.organization_id AND a.proposal_id=i.proposal_id
   AND a.kind='REVIEW_CHECK' AND a.state IN ('PENDING','RUNNING','UNKNOWN'))
 AND NOT EXISTS(SELECT 1 FROM official_review_backoff c WHERE c.organization_id=i.organization_id AND c.repository_id=i.repository_id
   AND c.remote_id=i.remote_id::text AND c.installation_id=i.installation_id::text AND c.until_at>clock_timestamp())
 AND (SELECT count(*) FROM review_check_intents q WHERE q.organization_id=i.organization_id AND q.created_at>clock_timestamp()-interval '10 minutes')<600
 AND review_check_revocation_basis(i.operation_id) IS NOT NULL
ORDER BY coalesce(d.until_at,i.created_at),i.created_at,i.operation_id LIMIT 1
"#;
