use super::*;
use crate::provider_backoff::{self, ConnectionKey};
use sqlx::{Postgres, Transaction};
pub(super) async fn transaction(
    pool: &PgPool,
) -> Result<Transaction<'_, Postgres>, PrLifecycleError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='5s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL statement_timeout='10s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
pub(super) async fn claim(pool: &PgPool, worker: Uuid) -> Result<Option<Lease>, PrLifecycleError> {
    let mut tx = transaction(pool).await?;
    let candidate:Option<(Uuid,Uuid)>=sqlx::query_as("SELECT p.id,p.organization_id FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id LEFT JOIN proposal_pr_poll q ON q.proposal_id=p.id
      WHERE pr_lifecycle_scope(p.organization_id,p.id,p.repository_id) IS NOT NULL
       AND coalesce(q.attempt,0)<2147483647 AND (q.proposal_id IS NULL OR q.leased_until<=clock_timestamp() OR (q.worker IS NULL AND (q.next_at<=clock_timestamp() OR q.scope IS DISTINCT FROM pr_lifecycle_scope(p.organization_id,p.id,p.repository_id) OR r.ref_wake_version>q.wake_version OR EXISTS(SELECT 1 FROM proposal_ref_refresh f WHERE f.proposal_id=p.id AND f.generation>q.refresh_version))))
       AND NOT EXISTS(SELECT 1 FROM official_review_backoff c WHERE c.organization_id=p.organization_id AND c.repository_id=p.repository_id AND c.remote_id IN (r.remote_id,b.remote_id) AND c.installation_id IN (r.installation_id,b.installation_id) AND c.until_at>clock_timestamp())
      ORDER BY coalesce(q.next_at,p.created_at),p.id FOR UPDATE OF p SKIP LOCKED LIMIT 1").fetch_optional(&mut *tx).await?;
    let Some((proposal, org)) = candidate else {
        tx.commit().await?;
        return Ok(None);
    };
    let result:Option<Lease>=sqlx::query_as("INSERT INTO proposal_pr_poll(proposal_id,organization_id,repository_id,scope,worker,attempt,leased_until,wake_version,refresh_version)
      SELECT p.id,p.organization_id,p.repository_id,pr_lifecycle_scope(p.organization_id,p.id,p.repository_id),$3,1,clock_timestamp()+interval '90 seconds',r.ref_wake_version,coalesce((SELECT max(f.generation) FROM proposal_ref_refresh f WHERE f.proposal_id=p.id),0) FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id WHERE p.id=$1 AND p.organization_id=$2 AND pr_lifecycle_scope(p.organization_id,p.id,p.repository_id) IS NOT NULL
      ON CONFLICT(proposal_id) DO UPDATE SET repository_id=excluded.repository_id,scope=excluded.scope,worker=excluded.worker,attempt=proposal_pr_poll.attempt+1,leased_until=excluded.leased_until,wake_version=excluded.wake_version,refresh_version=excluded.refresh_version,reason='CLAIMED'
      WHERE proposal_pr_poll.attempt<2147483647 AND (proposal_pr_poll.leased_until<=clock_timestamp() OR (proposal_pr_poll.worker IS NULL AND (proposal_pr_poll.next_at<=clock_timestamp() OR excluded.scope IS DISTINCT FROM proposal_pr_poll.scope OR excluded.wake_version>proposal_pr_poll.wake_version OR excluded.refresh_version>proposal_pr_poll.refresh_version)))
      RETURNING proposal_id,organization_id,repository_id,scope,worker,attempt")
      .bind(proposal).bind(org).bind(worker).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn publish(
    pool: &PgPool,
    lease: &Lease,
    result: Result<serde_json::Value, Failure>,
) -> Result<PrLifecycleWork, PrLifecycleError> {
    let mut tx = transaction(pool).await?;
    sqlx::query("SELECT id FROM proposals WHERE id=$1 AND organization_id=$2 FOR UPDATE")
        .bind(lease.proposal_id)
        .bind(lease.organization_id)
        .execute(&mut *tx)
        .await?;
    let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM proposal_pr_poll WHERE proposal_id=$1 AND organization_id=$2 AND worker=$3 AND attempt=$4 AND leased_until>clock_timestamp() FOR UPDATE)")
      .bind(lease.proposal_id).bind(lease.organization_id).bind(lease.worker).bind(lease.attempt).fetch_one(&mut *tx).await?;
    if !live {
        return Ok(PrLifecycleWork::LeaseLost(lease.proposal_id));
    }
    sqlx::query("SELECT r.id FROM repositories r JOIN proposals p ON p.repository_id=r.id AND p.organization_id=r.organization_id JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id WHERE p.id=$1 AND p.organization_id=$2 FOR SHARE OF r,b")
      .bind(lease.proposal_id).bind(lease.organization_id).execute(&mut *tx).await?;
    let current: bool =
        sqlx::query_scalar("SELECT $4::jsonb IS NOT DISTINCT FROM pr_lifecycle_scope($1,$2,$3)")
            .bind(lease.organization_id)
            .bind(lease.proposal_id)
            .bind(lease.repository_id)
            .bind(&lease.scope)
            .fetch_one(&mut *tx)
            .await?;
    if let Err(failure) = &result
        && failure.cooldown
    {
        provider_backoff::defer(
            &mut tx,
            &ConnectionKey {
                organization: lease.organization_id,
                repository: lease.repository_id,
                remote_id: &lease.scope.remote_id,
                installation_id: &lease.scope.installation_id,
            },
            failure.delay,
        )
        .await?;
    }
    if !current {
        finish(&mut tx, lease, "SUPERSEDED", 5, None, None).await?;
        tx.commit().await?;
        return Ok(PrLifecycleWork::Superseded(lease.proposal_id));
    }
    let evidence = match result {
        Ok(value) => value,
        Err(failure) => {
            finish(&mut tx, lease, failure.reason, failure.delay, None, None).await?;
            tx.commit().await?;
            return Ok(PrLifecycleWork::Deferred(lease.proposal_id));
        }
    };
    let bytes =
        serde_json::to_vec(&serde_json::json!({"scope":&lease.scope.0,"evidence":&evidence}))
            .map_err(|_| PrLifecycleError::Unavailable)?;
    let fingerprint = format!("{:x}", Sha256::digest(bytes));
    let prior: Option<String> =
        sqlx::query_scalar("SELECT fingerprint FROM proposal_pr_poll WHERE proposal_id=$1")
            .bind(lease.proposal_id)
            .fetch_one(&mut *tx)
            .await?;
    let observation = if prior.as_deref() == Some(&fingerprint) {
        None
    } else {
        Some(Uuid::new_v4())
    };
    if let Some(id) = observation {
        let (audit, event) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO proposal_pr_observations(id,organization_id,proposal_id,repository_id,scope,worker,attempt,evidence,fingerprint,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
          .bind(id).bind(lease.organization_id).bind(lease.proposal_id).bind(lease.repository_id).bind(&lease.scope).bind(lease.worker).bind(lease.attempt).bind(&evidence).bind(&fingerprint).bind(audit).bind(event).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,action,entity_id,after_ref,result) VALUES($1,$2,'PR_LIFECYCLE_OBSERVED',$3,$4,$5)")
          .bind(audit).bind(lease.organization_id).bind(lease.proposal_id).bind(id.to_string()).bind(evidence["state"].as_str().ok_or(PrLifecycleError::Unavailable)?).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PR_LIFECYCLE_OBSERVED',$3,$4)")
          .bind(event).bind(lease.organization_id).bind(lease.proposal_id).bind(serde_json::json!({"observation_id":id,"fingerprint":&fingerprint,"state":&evidence["state"]})).execute(&mut *tx).await?;
    }
    finish(
        &mut tx,
        lease,
        "OBSERVED",
        300,
        Some(&fingerprint),
        observation,
    )
    .await?;
    tx.commit().await?;
    Ok(PrLifecycleWork::Observed(lease.proposal_id, observation))
}
async fn finish(
    tx: &mut Transaction<'_, Postgres>,
    lease: &Lease,
    reason: &str,
    delay: u32,
    fingerprint: Option<&str>,
    observation: Option<Uuid>,
) -> Result<(), PrLifecycleError> {
    let count=sqlx::query("UPDATE proposal_pr_poll SET worker=NULL,leased_until=NULL,reason=$5,next_at=clock_timestamp()+make_interval(secs=>$6),fingerprint=coalesce($7,fingerprint),last_observation=coalesce($8,last_observation),checked_at=CASE WHEN $5='OBSERVED' THEN clock_timestamp() ELSE checked_at END,observed_refresh_version=CASE WHEN $5='OBSERVED' THEN refresh_version ELSE observed_refresh_version END WHERE proposal_id=$1 AND organization_id=$2 AND worker=$3 AND attempt=$4 AND leased_until>clock_timestamp()")
      .bind(lease.proposal_id).bind(lease.organization_id).bind(lease.worker).bind(lease.attempt).bind(reason).bind(f64::from(delay)).bind(fingerprint).bind(observation).execute(&mut **tx).await?.rows_affected();
    if count != 1 {
        return Err(PrLifecycleError::Unavailable);
    }
    Ok(())
}
