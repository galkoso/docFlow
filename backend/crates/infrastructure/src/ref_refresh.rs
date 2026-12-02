//! User-requested ref observation. Admission and status never perform provider IO.
use specspace_application::proposal::IdempotencyKey;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum RefRefreshError {
    NotFound,
    Conflict,
    Quota,
    Unavailable,
}
impl From<sqlx::Error> for RefRefreshError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}
#[derive(Debug, PartialEq, Eq, FromRow)]
pub struct RefRefreshTicket {
    pub request_id: Uuid,
    pub proposal_id: Uuid,
}
#[derive(Debug, PartialEq, Eq)]
pub struct RefRefreshStatus {
    pub ticket: RefRefreshTicket,
    pub state: &'static str,
}
#[derive(FromRow)]
struct StatusRow {
    generation: i64,
    repository_version: i64,
    refresh_version: Option<i64>,
    observed_refresh_version: Option<i64>,
    worker: Option<Uuid>,
    live: Option<bool>,
    reason: Option<String>,
}
pub struct PgRefRefresh {
    pool: PgPool,
}
impl PgRefRefresh {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
    pub async fn request(
        &self,
        actor: Uuid,
        proposal: Uuid,
        key: &IdempotencyKey,
    ) -> Result<RefRefreshTicket, RefRefreshError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='3s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("ref-refresh:{actor}"))
            .execute(&mut *tx)
            .await?;
        let (org, repo, version, state) = scope(&mut tx, actor, proposal, true).await?;
        let prior: Option<RefRefreshTicket> = sqlx::query_as("SELECT id AS request_id,proposal_id FROM proposal_ref_refresh WHERE actor_id=$1 AND idempotency_key=$2")
            .bind(actor).bind(key.as_str()).fetch_optional(&mut *tx).await?;
        if let Some(ticket) = prior {
            if ticket.proposal_id != proposal {
                return Err(RefRefreshError::Conflict);
            }
            tx.commit().await?;
            return Ok(ticket);
        }
        if !matches!(
            state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
        ) {
            return Err(RefRefreshError::Conflict);
        }
        // Serialize organization-wide admission, across proposals and actors.
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        let (organization_count, actor_count, proposal_count): (i64,i64,i64) = sqlx::query_as("SELECT count(*),(SELECT count(*) FROM proposal_ref_refresh WHERE actor_id=$2 AND requested_at>clock_timestamp()-interval '1 minute'),count(*) FILTER(WHERE proposal_id=$3) FROM proposal_ref_refresh WHERE organization_id=$1 AND requested_at>clock_timestamp()-interval '1 minute'")
            .bind(org).bind(actor).bind(proposal).fetch_one(&mut *tx).await?;
        if organization_count >= 60 || actor_count >= 10 || proposal_count >= 10 {
            return Err(RefRefreshError::Quota);
        }
        let (id, audit, event) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let generation: i64 = sqlx::query_scalar("INSERT INTO proposal_ref_refresh(id,organization_id,proposal_id,repository_id,actor_id,idempotency_key,repository_version,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING generation")
            .bind(id).bind(org).bind(proposal).bind(repo).bind(actor).bind(key.as_str()).bind(version).bind(audit).bind(event).fetch_one(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,result) VALUES($1,$2,$3,'PROPOSAL_REF_REFRESH_REQUESTED',$4,$5,'QUEUED')")
            .bind(audit).bind(org).bind(actor).bind(proposal).bind(id.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_REF_REFRESH_REQUESTED',$3,$4)")
            .bind(event).bind(org).bind(proposal).bind(serde_json::json!({"request_id":id,"generation":generation})).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(RefRefreshTicket {
            request_id: id,
            proposal_id: proposal,
        })
    }
    pub async fn status(
        &self,
        actor: Uuid,
        proposal: Uuid,
        request: Uuid,
    ) -> Result<RefRefreshStatus, RefRefreshError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='3s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        let (_, _, version, state) = scope(&mut tx, actor, proposal, false).await?;
        let row: Option<StatusRow> = sqlx::query_as("SELECT f.generation,f.repository_version,q.refresh_version,q.observed_refresh_version,q.worker,q.leased_until>clock_timestamp() AS live,q.reason FROM proposal_ref_refresh f LEFT JOIN proposal_ref_poll q ON q.proposal_id=f.proposal_id WHERE f.id=$1 AND f.proposal_id=$2 AND f.actor_id=$3")
            .bind(request).bind(proposal).bind(actor).fetch_optional(&mut *tx).await?;
        let Some(row) = row else {
            return Err(RefRefreshError::NotFound);
        };
        let state = if version != row.repository_version
            || !matches!(
                state.as_str(),
                "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
            ) {
            "SUPERSEDED"
        } else if row.observed_refresh_version.unwrap_or(0) >= row.generation {
            "OBSERVED"
        } else if row.refresh_version.unwrap_or(0) < row.generation {
            "QUEUED"
        } else if row.worker.is_some() && row.live == Some(true) {
            "RUNNING"
        } else if row.worker.is_some() {
            "QUEUED"
        } else {
            match row.reason.as_deref() {
                Some("OBSERVED") => "OBSERVED",
                Some("SUPERSEDED") => "SUPERSEDED",
                _ => "DEFERRED",
            }
        };
        tx.commit().await?;
        Ok(RefRefreshStatus {
            ticket: RefRefreshTicket {
                request_id: request,
                proposal_id: proposal,
            },
            state,
        })
    }
}
async fn scope(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    proposal: Uuid,
    write: bool,
) -> Result<(Uuid, Uuid, i64, String), RefRefreshError> {
    if write {
        sqlx::query("SELECT id FROM proposals WHERE id=$1 FOR UPDATE")
            .bind(proposal)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query_as("SELECT p.organization_id,p.repository_id,r.ref_configuration_version,p.state FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE p.id=$2 AND u.status='ACTIVE' AND r.provider='GITHUB' AND r.default_branch='main' FOR SHARE OF p,r,m,u")
        .bind(actor).bind(proposal).fetch_optional(&mut **tx).await?.ok_or(RefRefreshError::NotFound)
}
