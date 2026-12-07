//! PostgreSQL persistence primitives; provider calls never hold a DB transaction.
//! Ref refresh admission shares the fenced system observer, not provider writes.
pub mod ai_bundle_worker;
pub mod ai_bundles;
pub mod ai_import_archive;
pub mod ai_import_cleanup;
pub mod authorization;
pub mod base_updates;
pub mod bundle_assembly;
pub mod bundle_storage;
pub mod comparison_authorization;
pub mod comparison_worker;
pub mod comparisons;
pub mod creation_context;
pub mod delivery;
pub mod discussion_provider_sync;
pub mod discussions;
pub mod drafts;
pub mod github_source;
pub mod github_webhooks;
pub mod index_worker;
pub mod login_flows;
pub mod merges;
pub mod native_enforcement_backoff;
pub mod official_reviews;
pub mod oidc;
/// Durable provider lifecycle and draft facts, separate from site review decisions.
pub mod pr_lifecycle;
pub mod pr_sync;
pub mod pr_sync_worker;
pub mod product_questions;
pub mod proposal_lifecycle;
pub mod proposal_worker;
pub mod proposals;
mod provider_backoff;
pub mod provider_conversation_sync;
pub mod provisioning;
pub mod ref_refresh;
pub mod ref_sync;
pub mod restoration_worker;
pub mod restorations;
mod review_approval_coverage;
pub mod review_authorization;
pub mod review_check_worker;
pub mod review_checks;
pub mod review_configuration;
mod review_coverage;
pub mod review_files;
pub mod review_readiness;
pub mod review_snapshots;
pub mod review_submissions;
pub mod review_visits;
pub mod review_worker;
pub mod save_verification;
pub mod save_worker;
pub mod saves;
pub mod search_index;
pub mod secrets;
pub mod sessions;
pub mod unit_approvals;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations");

#[derive(Debug, FromRow)]
pub struct LeasedJob {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub operation_id: Option<Uuid>,
    pub kind: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
}

/// Claims only queued work. An expired RUNNING operation must be reconciled with
/// its provider before a separate recovery action can safely requeue it.
pub async fn lease_job(
    pool: &PgPool,
    worker_id: Uuid,
    lease_seconds: i32,
) -> Result<Option<LeasedJob>, sqlx::Error> {
    if !(1..=3600).contains(&lease_seconds) {
        return Err(sqlx::Error::Protocol("invalid lease duration".into()));
    }
    sqlx::query_as::<_, LeasedJob>(
        "WITH candidate AS (
          SELECT id FROM jobs
          WHERE state = 'QUEUED' AND kind NOT IN ('INDEX_SNAPSHOT','CREATE_PROPOSAL','SAVE_PROPOSAL','COMPARE_PROPOSAL','SUBMIT_REVIEW','SYNC_REVIEW_PR','PUBLISH_REVIEW_CHECK') AND available_at <= now() AND attempts < max_attempts
          ORDER BY created_at, id FOR UPDATE SKIP LOCKED LIMIT 1
        )
        UPDATE jobs SET state = 'RUNNING', lease_owner = $1,
          leased_until = now() + make_interval(secs => $2), heartbeat_at = now(),
          attempts = attempts + 1
        FROM candidate WHERE jobs.id = candidate.id
        RETURNING jobs.id, organization_id, operation_id, kind, payload, attempts",
    )
    .bind(worker_id)
    .bind(f64::from(lease_seconds))
    .fetch_optional(pool)
    .await
}

/// Fencing by owner and unexpired lease prevents a late worker completing work
/// that recovery has already reassigned. Returns false when the lease was lost.
pub async fn complete_job(
    pool: &PgPool,
    job_id: Uuid,
    worker_id: Uuid,
    result: serde_json::Value,
) -> Result<bool, sqlx::Error> {
    let updated = sqlx::query(
        "UPDATE jobs SET state = 'SUCCEEDED', result = $3, lease_owner = NULL,
          leased_until = NULL
        WHERE id = $1 AND lease_owner = $2 AND state = 'RUNNING' AND leased_until > now() AND kind NOT IN ('SUBMIT_REVIEW','SYNC_REVIEW_PR','PUBLISH_REVIEW_CHECK')",
    )
    .bind(job_id)
    .bind(worker_id)
    .bind(result)
    .execute(pool)
    .await?;
    Ok(updated.rows_affected() == 1)
}
