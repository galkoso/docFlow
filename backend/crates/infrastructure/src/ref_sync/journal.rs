use super::*;
use crate::provider_backoff::{self, ConnectionKey};
use sqlx::{Postgres, Transaction};
async fn transaction(pool: &PgPool) -> Result<Transaction<'_, Postgres>, RefSyncError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='5s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL statement_timeout='10s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}
pub(super) async fn claim(pool: &PgPool, worker: Uuid) -> Result<Option<Lease>, RefSyncError> {
    let mut tx = transaction(pool).await?;
    let candidate:Option<(Uuid,Uuid)>=sqlx::query_as("SELECT p.id,p.organization_id FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id LEFT JOIN proposal_ref_poll q ON q.proposal_id=p.id
      WHERE p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND r.provider='GITHUB' AND r.default_branch='main'
      AND (q.proposal_id IS NULL OR (q.worker IS NULL AND (q.next_at<=clock_timestamp() OR r.ref_wake_version>q.wake_version OR EXISTS(SELECT 1 FROM proposal_ref_refresh f WHERE f.proposal_id=p.id AND f.generation>q.refresh_version))) OR q.leased_until<=clock_timestamp()) AND coalesce(q.attempt,0)<2147483647
      AND NOT EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id AND o.proposal_id=p.id AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND o.state IN ('PENDING','RUNNING','UNKNOWN'))
      AND NOT EXISTS(SELECT 1 FROM official_review_backoff b WHERE b.organization_id=p.organization_id AND b.repository_id=p.repository_id AND b.remote_id IN (r.remote_id,ltrim(r.remote_id,'0+')) AND b.installation_id IN (r.installation_id,ltrim(r.installation_id,'0+')) AND b.until_at>clock_timestamp())
      ORDER BY coalesce(q.next_at,p.created_at),p.created_at,p.id FOR UPDATE OF p SKIP LOCKED LIMIT 1").fetch_optional(&mut *tx).await?;
    let Some((proposal, org)) = candidate else {
        tx.commit().await?;
        return Ok(None);
    };
    let lease:Option<Lease>=sqlx::query_as("INSERT INTO proposal_ref_poll(proposal_id,organization_id,repository_id,worker,attempt,leased_until,proposal_version,repository_version,remote_id,installation_id,branch,head_sha,target_sha,wake_version,refresh_version)
      SELECT p.id,p.organization_id,p.repository_id,$3,1,clock_timestamp()+interval '90 seconds',p.version,r.ref_configuration_version,r.remote_id,r.installation_id,p.branch,p.head_sha,p.target_sha,r.ref_wake_version,coalesce((SELECT max(f.generation) FROM proposal_ref_refresh f WHERE f.proposal_id=p.id),0) FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id WHERE p.id=$1 AND p.organization_id=$2
      ON CONFLICT(proposal_id) DO UPDATE SET worker=excluded.worker,attempt=proposal_ref_poll.attempt+1,leased_until=excluded.leased_until,proposal_version=excluded.proposal_version,repository_version=excluded.repository_version,repository_id=excluded.repository_id,remote_id=excluded.remote_id,installation_id=excluded.installation_id,branch=excluded.branch,head_sha=excluded.head_sha,target_sha=excluded.target_sha,wake_version=excluded.wake_version,refresh_version=excluded.refresh_version,reason='CLAIMED'
      WHERE proposal_ref_poll.attempt<2147483647 AND ((proposal_ref_poll.worker IS NULL AND (proposal_ref_poll.next_at<=clock_timestamp() OR excluded.wake_version>proposal_ref_poll.wake_version OR excluded.refresh_version>proposal_ref_poll.refresh_version)) OR proposal_ref_poll.leased_until<=clock_timestamp())
      RETURNING proposal_id,organization_id,repository_id,worker,attempt,proposal_version,repository_version,remote_id,installation_id,branch,head_sha,target_sha,ref_state")
      .bind(proposal).bind(org).bind(worker).fetch_optional(&mut *tx).await?;
    tx.commit().await?;
    Ok(lease)
}
async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    lease: &Lease,
) -> Result<Option<bool>, RefSyncError> {
    sqlx::query("SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE")
        .bind(lease.organization_id)
        .bind(lease.proposal_id)
        .execute(&mut **tx)
        .await?;
    let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM proposal_ref_poll WHERE proposal_id=$1 AND organization_id=$2 AND worker=$3 AND attempt=$4 AND leased_until>clock_timestamp() FOR UPDATE)")
      .bind(lease.proposal_id).bind(lease.organization_id).bind(lease.worker).bind(lease.attempt).fetch_one(&mut **tx).await?;
    if !live {
        return Ok(None);
    }
    let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id WHERE p.id=$1 AND p.organization_id=$2 AND p.repository_id=$3 AND p.version=$4 AND r.ref_configuration_version=$5 AND p.branch=$6 AND p.head_sha=$7 AND p.target_sha=$8 AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND r.provider='GITHUB' AND r.default_branch='main' AND r.remote_id=$9 AND r.installation_id=$10 AND NOT EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id AND o.proposal_id=p.id AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND o.state IN ('PENDING','RUNNING','UNKNOWN')) FOR SHARE OF p,r)")
      .bind(lease.proposal_id).bind(lease.organization_id).bind(lease.repository_id).bind(lease.proposal_version).bind(lease.repository_version).bind(&lease.branch).bind(&lease.head_sha).bind(&lease.target_sha).bind(&lease.remote_id).bind(&lease.installation_id).fetch_one(&mut **tx).await?;
    Ok(Some(current))
}
async fn finish(
    tx: &mut Transaction<'_, Postgres>,
    lease: &Lease,
    reason: &str,
    delay: u32,
    state: Option<&str>,
    observation: Option<Uuid>,
) -> Result<(), RefSyncError> {
    let changed=sqlx::query("UPDATE proposal_ref_poll SET worker=NULL,leased_until=NULL,reason=$5,observed_refresh_version=CASE WHEN $5='OBSERVED' THEN refresh_version ELSE observed_refresh_version END,next_at=clock_timestamp()+make_interval(secs=>$6),ref_state=coalesce($7,ref_state),last_observation=coalesce($8,last_observation),checked_at=CASE WHEN $5='OBSERVED' THEN clock_timestamp() ELSE checked_at END WHERE organization_id=$1 AND proposal_id=$2 AND worker=$3 AND attempt=$4 AND leased_until>clock_timestamp()")
      .bind(lease.organization_id).bind(lease.proposal_id).bind(lease.worker).bind(lease.attempt).bind(reason).bind(f64::from(delay)).bind(state).bind(observation).execute(&mut **tx).await?.rows_affected();
    if changed != 1 {
        return Err(RefSyncError::Unavailable);
    }
    Ok(())
}
pub(super) async fn publish(
    pool: &PgPool,
    lease: &Lease,
    samples: Samples,
) -> Result<RefSyncWork, RefSyncError> {
    let mut tx = transaction(pool).await?;
    match lock(&mut tx, lease).await? {
        None => return Ok(RefSyncWork::LeaseLost(lease.proposal_id)),
        Some(false) => {
            if let Some(error) = &samples.failure {
                cooldown(&mut tx, lease, error).await?;
            }
            finish(&mut tx, lease, "SUPERSEDED", 5, None, None).await?;
            tx.commit().await?;
            return Ok(RefSyncWork::Superseded(lease.proposal_id));
        }
        Some(true) => {}
    }
    if let Some(error) = &samples.failure {
        cooldown(&mut tx, lease, error).await?;
    }
    let state = samples.state();
    let head: &str = if matches!(state, "MOVING" | "UNCONFIRMED") {
        &lease.head_sha
    } else {
        samples.values[0]
            .sha()
            .map_or(lease.head_sha.as_str(), CommitSha::as_str)
    };
    let target: &str = if matches!(state, "MOVING" | "UNCONFIRMED") {
        &lease.target_sha
    } else {
        samples.values[1]
            .sha()
            .map_or(lease.target_sha.as_str(), CommitSha::as_str)
    };
    let changed = head != lease.head_sha
        || target != lease.target_sha
        || (state != lease.ref_state && (lease.ref_state != "INITIAL" || state != "SYNCED"));
    let observation = changed.then(Uuid::new_v4);
    if let Some(id) = observation {
        let (audit, event) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO proposal_ref_observations(id,organization_id,proposal_id,repository_id,worker,attempt,prior_version,applied_version,repository_version,old_head,old_target,new_head,new_target,samples,ref_state,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$7+1,$8,$9,$10,$11,$12,$13,$14,$15,$16)")
         .bind(id).bind(lease.organization_id).bind(lease.proposal_id).bind(lease.repository_id).bind(lease.worker).bind(lease.attempt).bind(lease.proposal_version).bind(lease.repository_version).bind(&lease.head_sha).bind(&lease.target_sha).bind(head).bind(target).bind(samples.values()).bind(state).bind(audit).bind(event).execute(&mut *tx).await?;
        sqlx::query("UPDATE proposals SET head_sha=$3,target_sha=$4,version=version+1,active_review_snapshot_id=NULL,state=CASE WHEN state='APPROVED' THEN 'IN_REVIEW' ELSE state END,updated_at=clock_timestamp() WHERE organization_id=$1 AND id=$2")
         .bind(lease.organization_id).bind(lease.proposal_id).bind(head).bind(target).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,action,entity_id,before_ref,after_ref,result) VALUES($1,$2,'PROPOSAL_REFS_SYNCHRONIZED',$3,$4,$5,$6)")
         .bind(audit).bind(lease.organization_id).bind(lease.proposal_id).bind(&lease.head_sha).bind(head).bind(state).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_REFS_SYNCHRONIZED',$3,$4)")
         .bind(event).bind(lease.organization_id).bind(lease.proposal_id).bind(serde_json::json!({"observation_id":id,"prior_version":lease.proposal_version,"applied_version":lease.proposal_version+1,"state":state})).execute(&mut *tx).await?;
    }
    finish(
        &mut tx,
        lease,
        samples.failure.as_ref().map_or("OBSERVED", |e| e.reason),
        samples
            .failure
            .as_ref()
            .map_or(if state == "MOVING" { 5 } else { 300 }, |e| e.delay),
        Some(state),
        observation,
    )
    .await?;
    tx.commit().await?;
    Ok(match observation {
        Some(id) => RefSyncWork::Updated(lease.proposal_id, id),
        None => RefSyncWork::Unchanged(lease.proposal_id),
    })
}
pub(super) async fn defer(
    pool: &PgPool,
    lease: &Lease,
    error: ReadFailure,
) -> Result<RefSyncWork, RefSyncError> {
    let mut tx = transaction(pool).await?;
    let Some(current) = lock(&mut tx, lease).await? else {
        return Ok(RefSyncWork::LeaseLost(lease.proposal_id));
    };
    cooldown(&mut tx, lease, &error).await?;
    finish(
        &mut tx,
        lease,
        if current { error.reason } else { "SUPERSEDED" },
        if current { error.delay } else { 5 },
        None,
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(if current {
        RefSyncWork::Deferred(lease.proposal_id)
    } else {
        RefSyncWork::Superseded(lease.proposal_id)
    })
}
async fn cooldown(
    tx: &mut Transaction<'_, Postgres>,
    lease: &Lease,
    error: &ReadFailure,
) -> Result<(), RefSyncError> {
    if error.cooldown {
        let remote = lease
            .remote_id
            .parse::<u64>()
            .map(|v| v.to_string())
            .unwrap_or_else(|_| lease.remote_id.clone());
        let install = lease
            .installation_id
            .parse::<u64>()
            .map(|v| v.to_string())
            .unwrap_or_else(|_| lease.installation_id.clone());
        provider_backoff::defer(
            tx,
            &ConnectionKey {
                organization: lease.organization_id,
                repository: lease.repository_id,
                remote_id: &remote,
                installation_id: &install,
            },
            error.delay,
        )
        .await?;
    }
    Ok(())
}
