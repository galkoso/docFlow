//! Maintainer proposal close/reopen transitions. Reopening is fenced to the
//! exact retained branch head and always starts a fresh review cycle.
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum ProposalLifecycleError {
    Invalid,
    NotFound,
    Forbidden,
    Stale,
    Unavailable,
}
impl From<sqlx::Error> for ProposalLifecycleError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProposalLifecycleResult {
    pub proposal: Uuid,
    pub state: String,
    pub version: i64,
    pub head: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ProposalReopenContext {
    pub repository: Uuid,
    pub remote_id: String,
    pub installation_id: String,
    pub branch: String,
    pub head: String,
    pub version: i64,
}

#[derive(FromRow)]
struct Current {
    organization: Uuid,
    state: String,
    role: String,
    version: i64,
    head: String,
    provider_blocked: bool,
    pending: bool,
}

#[derive(FromRow)]
struct ReopenRow {
    repository: Uuid,
    remote_id: String,
    installation_id: String,
    branch: String,
    head: String,
    state: String,
    role: String,
    version: i64,
    provider_blocked: bool,
    pending: bool,
}

pub struct PgProposalLifecycle {
    pool: PgPool,
}
impl PgProposalLifecycle {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn close(
        &self,
        actor: Uuid,
        proposal: Uuid,
        expected_version: i64,
        reason: &str,
    ) -> Result<ProposalLifecycleResult, ProposalLifecycleError> {
        let reason = reason.trim();
        if actor.is_nil()
            || proposal.is_nil()
            || expected_version <= 0
            || reason.is_empty()
            || reason.len() > 1000
            || reason.contains('\0')
        {
            return Err(ProposalLifecycleError::Invalid);
        }
        let mut tx = self.transaction().await?;
        let current = self.current(&mut tx, actor, proposal).await?;
        require_maintainer(&current)?;
        if !matches!(
            current.state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
        ) || current.version != expected_version
            || current.pending
            || current.version == i64::MAX
        {
            return Err(ProposalLifecycleError::Stale);
        }
        let result = self
            .record(
                &mut tx,
                actor,
                proposal,
                &current,
                "CLOSE",
                "CLOSED",
                expected_version + 1,
                reason,
            )
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    /// Resolves the exact, authorized provider binding before any Git read.
    pub async fn reopen_context(
        &self,
        actor: Uuid,
        proposal: Uuid,
        expected_version: i64,
        expected_head: &str,
    ) -> Result<ProposalReopenContext, ProposalLifecycleError> {
        if actor.is_nil() || proposal.is_nil() || expected_version <= 0 || !valid_sha(expected_head)
        {
            return Err(ProposalLifecycleError::Invalid);
        }
        let row = sqlx::query_as::<_, ReopenRow>(
            "SELECT p.repository_id AS repository,r.remote_id,r.installation_id,p.branch,p.head_sha AS head,
                    p.state,m.role,p.version,p.provider_review_blocked AS provider_blocked,
                    EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id
                      AND o.proposal_id=p.id AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC')
                      AND o.state IN ('PENDING','RUNNING','UNKNOWN')) AS pending
             FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
             JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1
             JOIN users u ON u.id=m.user_id AND u.status='ACTIVE'
             WHERE p.id=$2 AND r.provider='GITHUB' AND r.default_branch='main'",
        ).bind(actor).bind(proposal).fetch_optional(&self.pool).await?.ok_or(ProposalLifecycleError::NotFound)?;
        require_role(&row.role)?;
        if row.state != "CLOSED"
            || row.version != expected_version
            || row.head != expected_head
            || row.provider_blocked
            || row.pending
        {
            return Err(ProposalLifecycleError::Stale);
        }
        Ok(ProposalReopenContext {
            repository: row.repository,
            remote_id: row.remote_id,
            installation_id: row.installation_id,
            branch: row.branch,
            head: row.head,
            version: row.version,
        })
    }

    pub async fn reopen(
        &self,
        actor: Uuid,
        proposal: Uuid,
        expected_version: i64,
        expected_head: &str,
        observed_head: &str,
    ) -> Result<ProposalLifecycleResult, ProposalLifecycleError> {
        if !valid_sha(expected_head) || expected_head != observed_head {
            return Err(ProposalLifecycleError::Stale);
        }
        let mut tx = self.transaction().await?;
        let current = self.current(&mut tx, actor, proposal).await?;
        require_maintainer(&current)?;
        if current.state != "CLOSED"
            || current.version != expected_version
            || current.pending
            || current.provider_blocked
            || current.head != expected_head
            || current.version == i64::MAX
        {
            return Err(ProposalLifecycleError::Stale);
        }
        let original: Option<String> = sqlx::query_scalar(
            "SELECT original_state FROM (
               SELECT a.from_state AS original_state,a.created_at,a.id
               FROM proposal_lifecycle_actions a WHERE a.organization_id=$1 AND a.proposal_id=$2
                 AND a.action='CLOSE' AND a.head_sha=$3
               UNION ALL
               SELECT t.before_frame->>'state' AS original_state,t.created_at,t.id
               FROM provider_workflow_transitions t JOIN proposals p ON p.id=t.proposal_id AND p.organization_id=t.organization_id
               JOIN provider_workflow_transitions recovered ON recovered.id=p.last_provider_transition_id
                 AND recovered.kind='RECOVERED' AND recovered.created_at>t.created_at
               WHERE t.organization_id=$1 AND t.proposal_id=$2 AND t.kind='CLOSED'
                 AND t.after_frame->>'state'='CLOSED' AND t.after_frame->>'head_sha'=$3
             ) closures ORDER BY created_at DESC,id DESC LIMIT 1",
        ).bind(current.organization).bind(proposal).bind(expected_head).fetch_optional(&mut *tx).await?;
        let original = original.ok_or(ProposalLifecycleError::Stale)?;
        let state = if original == "DRAFT" {
            "DRAFT"
        } else {
            "IN_REVIEW"
        };
        let reason = "Branch head verified before reopening";
        let result = self
            .record(
                &mut tx,
                actor,
                proposal,
                &current,
                "REOPEN",
                state,
                expected_version + 1,
                reason,
            )
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn current(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: Uuid,
        proposal: Uuid,
    ) -> Result<Current, ProposalLifecycleError> {
        sqlx::query_as::<_, Current>(
            "SELECT p.organization_id AS organization,p.state,m.role,p.version,p.head_sha AS head,
                    p.provider_review_blocked AS provider_blocked,
                    EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id
                      AND o.proposal_id=p.id AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC')
                      AND o.state IN ('PENDING','RUNNING','UNKNOWN')) AS pending
             FROM proposals p JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1
             JOIN users u ON u.id=m.user_id AND u.status='ACTIVE'
             WHERE p.id=$2 FOR UPDATE OF p",
        ).bind(actor).bind(proposal).fetch_optional(&mut **tx).await?.ok_or(ProposalLifecycleError::NotFound)
    }

    #[allow(clippy::too_many_arguments)]
    async fn record(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: Uuid,
        proposal: Uuid,
        current: &Current,
        action: &str,
        state: &str,
        version: i64,
        reason: &str,
    ) -> Result<ProposalLifecycleResult, ProposalLifecycleError> {
        let id = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        let head = &current.head;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,result) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(audit).bind(current.organization).bind(actor)
            .bind(if action == "CLOSE" { "PROPOSAL_CLOSED" } else { "PROPOSAL_REOPENED" })
            .bind(proposal).bind(&current.state).bind(head).bind(reason)
            .execute(&mut **tx).await?;
        let from = &current.state;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_LIFECYCLE_CHANGED',$3,jsonb_build_object('action_id',$4,'action',$5,'from_state',$6,'to_state',$7,'version',$8,'head_sha',$9,'reason',$10))")
            .bind(event).bind(current.organization).bind(proposal).bind(id).bind(action)
            .bind(from).bind(state).bind(version).bind(head).bind(reason)
            .execute(&mut **tx).await?;
        sqlx::query("INSERT INTO proposal_lifecycle_actions(id,organization_id,proposal_id,actor_id,action,from_state,to_state,expected_version,resulting_version,head_sha,reason,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
            .bind(id).bind(current.organization).bind(proposal).bind(actor).bind(action)
            .bind(from).bind(state).bind(version-1).bind(version).bind(head).bind(reason)
            .bind(audit).bind(event).execute(&mut **tx).await?;
        let changed = sqlx::query("UPDATE proposals SET state=$3,active_review_snapshot_id=NULL,version=$4,updated_at=clock_timestamp() WHERE organization_id=$1 AND id=$2 AND state=$5 AND version=$6 AND head_sha=$7")
            .bind(current.organization).bind(proposal).bind(state).bind(version)
            .bind(from).bind(version-1).bind(head).execute(&mut **tx).await?.rows_affected();
        if changed != 1 {
            return Err(ProposalLifecycleError::Stale);
        }
        Ok(ProposalLifecycleResult {
            proposal,
            state: state.into(),
            version,
            head: head.clone(),
        })
    }

    async fn transaction(&self) -> Result<Transaction<'_, Postgres>, ProposalLifecycleError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

fn require_maintainer(row: &Current) -> Result<(), ProposalLifecycleError> {
    require_role(&row.role)
}
fn require_role(role: &str) -> Result<(), ProposalLifecycleError> {
    if matches!(role, "MAINTAINER" | "ADMIN") {
        Ok(())
    } else {
        Err(ProposalLifecycleError::Forbidden)
    }
}
fn valid_sha(value: &str) -> bool {
    (40..=128).contains(&value.len())
        && value.len().is_multiple_of(2)
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
