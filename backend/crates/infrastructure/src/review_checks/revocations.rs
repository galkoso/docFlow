//! Server-only local revocation admission. Reasons come from current database
//! facts; callers cannot supply an actor, reason, run, conclusion or proof.
use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use specspace_application::review_check_publication::{CheckPublicationPhase as P, CheckPurpose};
use specspace_git_adapter::checks::CheckResult;

impl PgReviewChecks {
    /// Server orchestration, not an HTTP/user intent. An unchanged evaluation
    /// returns None. A proved negative fact permanently revokes only its exact
    /// recorded run; restoring permissions cannot resurrect that old proof.
    pub async fn revoke_stale(
        &self,
        target: Uuid,
    ) -> Result<Option<CheckReservation>, CheckStoreError> {
        if target.is_nil() {
            return Err(CheckStoreError::Invalid);
        }
        let mut tx = self.transaction().await?;
        let scope:Option<(Uuid,Uuid)>=sqlx::query_as("SELECT organization_id,proposal_id FROM review_check_intents WHERE operation_id=$1 AND purpose='EVALUATION'")
            .bind(target).fetch_optional(&mut *tx).await?;
        let (org, proposal) = scope.ok_or(CheckStoreError::NotFound)?;
        // Shared writer order: proposal, organization quota, then memberships.
        sqlx::query("SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE")
            .bind(org)
            .bind(proposal)
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        let prior=sqlx::query_scalar::<_,Uuid>("SELECT id FROM review_check_revocations WHERE target_operation=$1 AND organization_id=$2 AND proposal_id=$3")
            .bind(target).bind(org).bind(proposal).fetch_optional(&mut *tx).await?;
        if let Some(operation) = prior {
            let old = read::load(&mut tx, org, operation)
                .await?
                .ok_or(CheckStoreError::InvalidRecord)?;
            if old.intent.source().publisher != CheckPublisher::SystemRevocation(operation)
                || old.intent.source().proposal != proposal
                || !matches!(old.intent.purpose(),CheckPurpose::Invalidation {check_operation,..} if *check_operation==target)
            {
                return Err(CheckStoreError::InvalidRecord);
            }
            tx.commit().await?;
            return Ok(Some(old));
        }
        let original = read::load(&mut tx, org, target)
            .await?
            .ok_or(CheckStoreError::NotFound)?;
        if !matches!(original.intent.purpose(), CheckPurpose::Evaluation { .. }) {
            return Err(CheckStoreError::NotFound);
        }
        let failed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_check_results WHERE check_operation=$1 AND result='FAILURE')")
            .bind(target).fetch_one(&mut *tx).await?;
        if original.intent.result() == CheckResult::Failure || failed {
            tx.commit().await?;
            return Ok(None);
        }
        let run = match journal::phase(&mut tx, &original.intent).await? {
            P::Created(run) | P::UpdateStarted(run) => run,
            _ => return Err(CheckStoreError::InvalidReceipt),
        };
        let binding: bool = sqlx::query_scalar("SELECT review_check_lock_scope($1,false)")
            .bind(target)
            .fetch_one(&mut *tx)
            .await?;
        if !binding {
            return Err(CheckStoreError::Stale);
        }
        sqlx::query("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=$1 ORDER BY m.user_id FOR SHARE OF m,u")
            .bind(org).execute(&mut *tx).await?;
        let basis: Option<Value> = sqlx::query_scalar("SELECT review_check_revocation_basis($1)")
            .bind(target)
            .fetch_one(&mut *tx)
            .await?;
        let Some(basis) = basis else {
            tx.commit().await?;
            return Ok(None);
        };
        let reason = read::invalidation_reason(basis.get("reason").and_then(Value::as_str))?;
        let (operation, audit, event) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        admission_limits(&mut tx, org, None, proposal, operation).await?;
        journal::connection_cooldown(&mut tx, org, &original.intent.source().repository).await?;
        let digest = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&json!([
                    "SYSTEM_CHECK_REVOCATION_PROOF_V1",
                    operation,
                    target,
                    original.intent.request_hash(),
                    basis
                ]))
                .map_err(|_| CheckStoreError::InvalidRecord)?
            )
        );
        sqlx::query("INSERT INTO review_check_revocations(id,organization_id,proposal_id,target_operation,target_run_id,source_request_hash,reason,basis,authority_digest,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(operation).bind(org).bind(proposal).bind(target).bind(run.get() as i64).bind(original.intent.request_hash()).bind(reason.code()).bind(&basis).bind(&digest).bind(audit).bind(event).execute(&mut *tx).await?;
        let mut source = original.intent.source().clone();
        source.operation = operation;
        source.publisher = CheckPublisher::SystemRevocation(operation);
        source.authority_digest = digest;
        let intent = CheckPublicationIntent::invalidate(source, reason, run, target)
            .map_err(|_| CheckStoreError::InvalidRecord)?;
        let job_id = reservation::reserve(&mut tx, &intent, None).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,'REVIEW_CHECK_REVOCATION_PROVEN',$3,$4,$5,$6)")
            .bind(audit).bind(org).bind(proposal).bind(target.to_string()).bind(operation).bind(reason.code()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'REVIEW_CHECK_REVOCATION_PROVEN',$3,$4)")
            .bind(event).bind(org).bind(proposal).bind(json!({"operation_id":operation,"target_operation":target,"reason":reason.code()})).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(CheckReservation {
            job_id,
            replayed: false,
            source_event: None,
            intent,
        }))
    }
}
