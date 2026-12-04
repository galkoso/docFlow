//! Durable, expected-head merge of the current main commit into a proposal
//! branch. Once the write marker exists, retries only observe the provider and
//! reconcile the exact operation receipt; they never send a second merge.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use specspace_application::comparison_reader::{BoundProviderFactory, RepositoryBinding};
use specspace_domain::BranchName;
use specspace_git_adapter::{CommitSha, GitError, GitProvider};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum BaseUpdateError {
    Invalid,
    NotFound,
    Forbidden,
    Stale,
    Busy,
    IdempotencyMismatch,
    Unavailable,
    ConflictStageMissing,
    ConflictStageUnsupported,
    LeaseLost,
}
impl From<sqlx::Error> for BaseUpdateError {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error().and_then(|e| e.constraint()) {
            Some("proposal_active_git_mutation") => Self::Busy,
            Some("git_operations_organization_id_actor_id_kind_idempotency_key_key") => {
                Self::IdempotencyMismatch
            }
            _ => Self::Unavailable,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct BaseUpdateAccepted {
    pub proposal_id: Uuid,
    pub operation_id: Uuid,
    pub job_id: Uuid,
    pub replayed: bool,
}

#[derive(Clone)]
pub struct BaseUpdateRequest {
    pub expected_head: String,
    pub expected_target: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BaseConflictContent {
    pub path: String,
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BaseConflictSummary {
    pub manifest: Value,
    pub recorded_at: chrono::DateTime<chrono::Utc>,
}

#[derive(FromRow)]
struct ConflictContentScope {
    repository: Uuid,
    remote_id: String,
    installation_id: String,
    conflict_manifest: Value,
}

#[derive(FromRow)]
struct ConflictSummaryRow {
    conflict_manifest: Value,
    recorded_at: chrono::DateTime<chrono::Utc>,
}

#[derive(FromRow)]
struct Scope {
    organization: Uuid,
    repository: Uuid,
    version: i64,
    branch: String,
    head: String,
    target: String,
    remote_id: String,
    installation_id: String,
    role: String,
}

#[derive(FromRow)]
pub struct BaseUpdateLease {
    pub operation: Uuid,
    pub job: Uuid,
    pub organization: Uuid,
    pub proposal: Uuid,
    pub repository: Uuid,
    pub actor: Uuid,
    pub branch: String,
    pub remote_id: String,
    pub installation_id: String,
    pub head: String,
    pub target: String,
    pub proposal_version: i64,
    pub request_hash: String,
    pub worker: Uuid,
    pub attempt: i32,
}

pub struct PgBaseUpdates {
    pool: PgPool,
}
impl PgBaseUpdates {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn reserve(
        &self,
        actor: Uuid,
        proposal: Uuid,
        idempotency_key: &str,
        request: BaseUpdateRequest,
        providers: Arc<dyn BoundProviderFactory>,
    ) -> Result<BaseUpdateAccepted, BaseUpdateError> {
        if actor.is_nil()
            || proposal.is_nil()
            || idempotency_key.is_empty()
            || idempotency_key.len() > 200
            || !idempotency_key.bytes().all(|b| b.is_ascii_graphic())
            || CommitSha::parse(request.expected_head.clone()).is_err()
            || CommitSha::parse(request.expected_target.clone()).is_err()
        {
            return Err(BaseUpdateError::Invalid);
        }
        let hash = request_hash(actor, proposal, &request);
        if let Some(replay) = self.replay(actor, proposal, idempotency_key, &hash).await? {
            return Ok(replay);
        }
        // Authorization is checked before provider reads.
        let scope = self.scope(actor, proposal).await?;
        if scope.head != request.expected_head || scope.target != request.expected_target {
            return Err(BaseUpdateError::Stale);
        }
        let binding = RepositoryBinding {
            repository: scope.repository,
            remote_id: scope
                .remote_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
            installation_id: scope
                .installation_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
        };
        let provider = providers
            .provider_bound(&binding)
            .await
            .map_err(|_| BaseUpdateError::Unavailable)?;
        let target = CommitSha::parse(scope.target.clone()).map_err(|_| BaseUpdateError::Stale)?;
        let head = CommitSha::parse(scope.head.clone()).map_err(|_| BaseUpdateError::Stale)?;
        if provider.main_head().await.map_err(provider_error)? != target
            || provider
                .branch_head(&BranchName::parse(&scope.branch).map_err(|_| BaseUpdateError::Stale)?)
                .await
                .map_err(provider_error)?
                != head
        {
            return Err(BaseUpdateError::Stale);
        }
        if provider
            .is_ancestor(&target, &head)
            .await
            .map_err(provider_error)?
        {
            return Err(BaseUpdateError::Stale);
        }
        match self
            .reserve_locked(actor, proposal, idempotency_key, &request, &hash, &scope)
            .await
        {
            Err(BaseUpdateError::IdempotencyMismatch) => self
                .replay(actor, proposal, idempotency_key, &hash)
                .await?
                .ok_or(BaseUpdateError::IdempotencyMismatch),
            result => result,
        }
    }

    pub async fn conflict_content(
        &self,
        actor: Uuid,
        proposal: Uuid,
        path: &str,
        providers: Arc<dyn BoundProviderFactory>,
    ) -> Result<BaseConflictContent, BaseUpdateError> {
        if actor.is_nil() || proposal.is_nil() {
            return Err(BaseUpdateError::Invalid);
        }
        let path = specspace_domain::RepositoryPath::parse(path.to_owned())
            .map_err(|_| BaseUpdateError::Invalid)?;
        let scope: ConflictContentScope = sqlx::query_as("SELECT i.repository_id AS repository,i.remote_id,i.installation_id,x.conflict_manifest FROM proposal_base_update_intents i JOIN proposal_base_update_results x ON x.operation_id=i.operation_id JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE i.proposal_id=$2 AND x.disposition='CONFLICT' AND p.version=i.proposal_version AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND u.status='ACTIVE' AND r.provider='GITHUB' AND r.default_branch='main' AND NOT EXISTS(SELECT 1 FROM proposal_base_update_results x2 JOIN proposal_base_update_intents i2 ON i2.operation_id=x2.operation_id WHERE i2.proposal_id=i.proposal_id AND (x2.created_at,x2.operation_id)>(x.created_at,x.operation_id)) ORDER BY x.created_at DESC LIMIT 1")
            .bind(actor).bind(proposal).fetch_optional(&self.pool).await?.ok_or(BaseUpdateError::NotFound)?;
        let manifest = scope.conflict_manifest;
        let file = manifest
            .get("files")
            .and_then(Value::as_array)
            .and_then(|files| {
                files
                    .iter()
                    .find(|file| file.get("path").and_then(Value::as_str) == Some(path.as_str()))
            })
            .ok_or(BaseUpdateError::ConflictStageMissing)?;
        let commit = |key: &str| -> Result<CommitSha, BaseUpdateError> {
            manifest
                .get(key)
                .and_then(Value::as_str)
                .ok_or(BaseUpdateError::ConflictStageMissing)
                .and_then(|sha| {
                    CommitSha::parse(sha.to_owned()).map_err(|_| BaseUpdateError::Unavailable)
                })
        };
        let binding = RepositoryBinding {
            repository: scope.repository,
            remote_id: scope
                .remote_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
            installation_id: scope
                .installation_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
        };
        let provider = providers
            .provider_bound(&binding)
            .await
            .map_err(|_| BaseUpdateError::Unavailable)?;
        let base_sha = commit("base_sha")?;
        let ours_sha = commit("ours_sha")?;
        let theirs_sha = commit("theirs_sha")?;
        let base =
            read_conflict_stage(provider.as_ref(), &path, &base_sha, file, "base_blob_sha").await?;
        let ours =
            read_conflict_stage(provider.as_ref(), &path, &ours_sha, file, "ours_blob_sha").await?;
        let theirs = read_conflict_stage(
            provider.as_ref(),
            &path,
            &theirs_sha,
            file,
            "theirs_blob_sha",
        )
        .await?;
        Ok(BaseConflictContent {
            path: path.as_str().to_owned(),
            base,
            ours,
            theirs,
        })
    }

    pub async fn conflict_summary(
        &self,
        actor: Uuid,
        proposal: Uuid,
    ) -> Result<BaseConflictSummary, BaseUpdateError> {
        let row: Option<ConflictSummaryRow> = sqlx::query_as("SELECT x.conflict_manifest,x.created_at AS recorded_at FROM proposal_base_update_results x JOIN proposal_base_update_intents i ON i.operation_id=x.operation_id JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE i.proposal_id=$2 AND x.disposition='CONFLICT' AND p.version=i.proposal_version AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND u.status='ACTIVE' AND NOT EXISTS(SELECT 1 FROM proposal_base_update_results x2 JOIN proposal_base_update_intents i2 ON i2.operation_id=x2.operation_id WHERE i2.proposal_id=i.proposal_id AND (x2.created_at,x2.operation_id)>(x.created_at,x.operation_id)) ORDER BY x.created_at DESC,x.operation_id DESC LIMIT 1")
            .bind(actor).bind(proposal).fetch_optional(&self.pool).await?;
        row.map(|row| BaseConflictSummary {
            manifest: row.conflict_manifest,
            recorded_at: row.recorded_at,
        })
        .ok_or(BaseUpdateError::NotFound)
    }

    async fn replay(
        &self,
        actor: Uuid,
        proposal: Uuid,
        key: &str,
        hash: &str,
    ) -> Result<Option<BaseUpdateAccepted>, BaseUpdateError> {
        let row: Option<(Uuid, Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT o.id,o.proposal_id,j.id,o.request_hash FROM git_operations o JOIN jobs j ON j.operation_id=o.id AND j.kind='UPDATE_PROPOSAL_BASE' WHERE o.actor_id=$1 AND o.kind='REFRESH_BASE' AND o.idempotency_key=$2",
        )
        .bind(actor)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        let Some((operation, proposal_id, job, prior_hash)) = row else {
            return Ok(None);
        };
        if proposal_id != proposal || prior_hash != hash {
            return Err(BaseUpdateError::IdempotencyMismatch);
        }
        Ok(Some(BaseUpdateAccepted {
            proposal_id,
            operation_id: operation,
            job_id: job,
            replayed: true,
        }))
    }

    async fn scope(&self, actor: Uuid, proposal: Uuid) -> Result<Scope, BaseUpdateError> {
        let scope: Scope = sqlx::query_as("SELECT p.organization_id AS organization,p.repository_id AS repository,p.version,p.branch,p.head_sha AS head,p.target_sha AS target,r.remote_id,r.installation_id,m.role FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE p.id=$2 AND u.status='ACTIVE' AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND r.provider='GITHUB' AND r.default_branch='main'")
            .bind(actor).bind(proposal).fetch_optional(&self.pool).await?.ok_or(BaseUpdateError::NotFound)?;
        if !matches!(scope.role.as_str(), "MAINTAINER" | "ADMIN") {
            return Err(BaseUpdateError::Forbidden);
        }
        Ok(scope)
    }

    async fn reserve_locked(
        &self,
        actor: Uuid,
        proposal: Uuid,
        key: &str,
        request: &BaseUpdateRequest,
        hash: &str,
        initial: &Scope,
    ) -> Result<BaseUpdateAccepted, BaseUpdateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='3s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE")
            .bind(initial.organization)
            .bind(proposal)
            .execute(&mut *tx)
            .await?;
        let current: Option<Scope> = sqlx::query_as("SELECT p.organization_id AS organization,p.repository_id AS repository,p.version,p.branch,p.head_sha AS head,p.target_sha AS target,r.remote_id,r.installation_id,m.role FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$3 JOIN users u ON u.id=m.user_id WHERE p.organization_id=$1 AND p.id=$2 AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND r.provider='GITHUB' AND r.default_branch='main' AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE' FOR SHARE OF p,r,m,u")
            .bind(initial.organization).bind(proposal).bind(actor).fetch_optional(&mut *tx).await?;
        let Some(current) = current else {
            let member: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM proposals p JOIN memberships m ON m.organization_id=p.organization_id JOIN users u ON u.id=m.user_id WHERE p.id=$1 AND m.user_id=$2 AND u.status='ACTIVE')")
                .bind(proposal).bind(actor).fetch_one(&mut *tx).await?;
            return Err(if member {
                BaseUpdateError::Forbidden
            } else {
                BaseUpdateError::NotFound
            });
        };
        if current.version != initial.version
            || current.head != request.expected_head
            || current.target != request.expected_target
            || current.branch != initial.branch
            || current.repository != initial.repository
            || current.remote_id != initial.remote_id
            || current.installation_id != initial.installation_id
        {
            return Err(BaseUpdateError::Stale);
        }
        let operation = Uuid::new_v4();
        let job = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha) VALUES($1,$2,$3,$4,'REFRESH_BASE',$5,$6,$7)")
            .bind(operation).bind(initial.organization).bind(proposal).bind(actor).bind(key).bind(hash).bind(&current.head).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO jobs(id,organization_id,operation_id,kind,payload) VALUES($1,$2,$3,'UPDATE_PROPOSAL_BASE',jsonb_build_object('operation_id',$3))")
            .bind(job).bind(initial.organization).bind(operation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_BASE_UPDATE_RESERVED',$4,$5,$6,'QUEUED')")
            .bind(audit).bind(initial.organization).bind(actor).bind(proposal).bind(&current.target).bind(operation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_BASE_UPDATE_RESERVED',$3,jsonb_build_object('operation_id',$4,'head_sha',$5,'target_sha',$6))")
            .bind(event).bind(initial.organization).bind(proposal).bind(operation).bind(&current.head).bind(&current.target).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO proposal_base_update_intents(operation_id,job_id,organization_id,proposal_id,repository_id,actor_id,branch,remote_id,installation_id,expected_head,expected_target,proposal_version,request_hash,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
            .bind(operation).bind(job).bind(initial.organization).bind(proposal).bind(initial.repository).bind(actor).bind(&current.branch).bind(&current.remote_id).bind(&current.installation_id).bind(&current.head).bind(&current.target).bind(current.version).bind(hash).bind(audit).bind(event).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(BaseUpdateAccepted {
            proposal_id: proposal,
            operation_id: operation,
            job_id: job,
            replayed: false,
        })
    }

    async fn transaction(&self) -> Result<Transaction<'_, Postgres>, BaseUpdateError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }

    pub async fn claim(
        &self,
        worker: Uuid,
        seconds: i32,
    ) -> Result<Option<BaseUpdateLease>, BaseUpdateError> {
        if worker.is_nil() || !(5..=300).contains(&seconds) {
            return Err(BaseUpdateError::Invalid);
        }
        let mut tx = self.transaction().await?;
        sqlx::query("UPDATE git_operations o SET state='UNKNOWN',updated_at=clock_timestamp() FROM proposal_base_update_intents i JOIN jobs j ON j.id=i.job_id WHERE i.operation_id=o.id AND j.kind='UPDATE_PROPOSAL_BASE' AND j.state='RUNNING' AND j.leased_until<=clock_timestamp() AND o.state='RUNNING' AND EXISTS(SELECT 1 FROM proposal_base_update_writes w WHERE w.operation_id=o.id)")
            .execute(&mut *tx).await?;
        let claimed: Option<(Uuid,Uuid,Uuid,i32)> = sqlx::query_as("WITH candidate AS (SELECT j.id FROM jobs j JOIN proposal_base_update_intents i ON i.job_id=j.id JOIN git_operations o ON o.id=i.operation_id WHERE j.kind='UPDATE_PROPOSAL_BASE' AND j.available_at<=clock_timestamp() AND (j.state='QUEUED' OR (j.state='RUNNING' AND j.leased_until<=clock_timestamp())) AND o.state IN ('PENDING','UNKNOWN') AND NOT EXISTS(SELECT 1 FROM proposal_base_update_results x WHERE x.operation_id=o.id) ORDER BY j.created_at,j.id FOR UPDATE OF j SKIP LOCKED LIMIT 1) UPDATE jobs j SET state='RUNNING',lease_owner=$1,attempts=attempts+1,leased_until=clock_timestamp()+make_interval(secs=>$2),heartbeat_at=clock_timestamp() FROM candidate c WHERE j.id=c.id RETURNING j.id,j.operation_id,j.organization_id,j.attempts")
            .bind(worker).bind(f64::from(seconds)).fetch_optional(&mut *tx).await?;
        let Some((job, operation, organization, attempt)) = claimed else {
            tx.commit().await?;
            return Ok(None);
        };
        let lease: Option<BaseUpdateLease> = sqlx::query_as("SELECT operation_id AS operation,job_id AS job,organization_id AS organization,proposal_id AS proposal,repository_id AS repository,actor_id AS actor,branch,remote_id,installation_id,expected_head AS head,expected_target AS target,proposal_version,request_hash,$2::uuid AS worker,$3::integer AS attempt FROM proposal_base_update_intents WHERE operation_id=$1")
            .bind(operation).bind(worker).bind(attempt).fetch_optional(&mut *tx).await?;
        let lease = lease.ok_or(BaseUpdateError::Unavailable)?;
        if lease.job != job || lease.organization != organization {
            return Err(BaseUpdateError::Unavailable);
        }
        tx.commit().await?;
        Ok(Some(lease))
    }

    async fn has_write(&self, lease: &BaseUpdateLease) -> Result<bool, BaseUpdateError> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM proposal_base_update_writes WHERE operation_id=$1)",
        )
        .bind(lease.operation)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn current_lease(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        l: &BaseUpdateLease,
    ) -> Result<(), BaseUpdateError> {
        let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM jobs WHERE id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$3 AND leased_until>clock_timestamp() FOR UPDATE)")
            .bind(l.job).bind(l.worker).bind(l.attempt).fetch_one(&mut **tx).await?;
        if !live {
            return Err(BaseUpdateError::LeaseLost);
        }
        Ok(())
    }

    async fn mark_started(&self, l: &BaseUpdateLease) -> Result<(), BaseUpdateError> {
        let mut tx = self.transaction().await?;
        sqlx::query("SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE")
            .bind(l.organization)
            .bind(l.proposal)
            .execute(&mut *tx)
            .await?;
        self.current_lease(&mut tx, l).await?;
        let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM proposal_base_update_intents i JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=i.actor_id JOIN users u ON u.id=m.user_id WHERE i.operation_id=$1 AND p.version=i.proposal_version AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND p.branch=i.branch AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND r.provider='GITHUB' AND r.default_branch='main' AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE')")
            .bind(l.operation).fetch_one(&mut *tx).await?;
        if !current {
            return Err(BaseUpdateError::Stale);
        }
        sqlx::query("INSERT INTO proposal_base_update_writes(operation_id,expected_head,expected_target,fence_worker,fence_attempt) VALUES($1,$2,$3,$4,$5)")
            .bind(l.operation).bind(&l.head).bind(&l.target).bind(l.worker).bind(l.attempt).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_BASE_UPDATE_WRITE_STARTED',$4,$5,$6,'STARTED')")
            .bind(Uuid::new_v4()).bind(l.organization).bind(l.actor).bind(l.proposal).bind(&l.head).bind(l.operation).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE git_operations SET state='RUNNING',updated_at=clock_timestamp() WHERE id=$1",
        )
        .bind(l.operation)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn heartbeat(&self, l: &BaseUpdateLease, seconds: i32) -> Result<(), BaseUpdateError> {
        let mut tx = self.transaction().await?;
        self.current_lease(&mut tx, l).await?;
        let n = sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()+make_interval(secs=>$2),heartbeat_at=clock_timestamp() WHERE id=$1 AND state='RUNNING' AND lease_owner=$3 AND attempts=$4 AND leased_until>clock_timestamp()")
            .bind(l.job).bind(f64::from(seconds)).bind(l.worker).bind(l.attempt).execute(&mut *tx).await?.rows_affected();
        if n != 1 {
            return Err(BaseUpdateError::LeaseLost);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn defer(&self, l: &BaseUpdateLease, delay_seconds: i32) -> Result<(), BaseUpdateError> {
        let mut tx = self.transaction().await?;
        self.current_lease(&mut tx, l).await?;
        let has_write: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM proposal_base_update_writes WHERE operation_id=$1)",
        )
        .bind(l.operation)
        .fetch_one(&mut *tx)
        .await?;
        if has_write {
            sqlx::query("UPDATE git_operations SET state='UNKNOWN',error_code='BASE_UPDATE_OUTCOME_UNCONFIRMED',updated_at=clock_timestamp() WHERE id=$1 AND state IN ('RUNNING','UNKNOWN')").bind(l.operation).execute(&mut *tx).await?;
        }
        sqlx::query("UPDATE jobs SET state='QUEUED',available_at=clock_timestamp()+make_interval(secs=>$2),lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('phase','OBSERVING') WHERE id=$1 AND state='RUNNING' AND lease_owner=$3 AND attempts=$4")
            .bind(l.job).bind(f64::from(delay_seconds)).bind(l.worker).bind(l.attempt).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn resolve(
        &self,
        l: &BaseUpdateLease,
        disposition: &str,
        new_head: Option<&CommitSha>,
        observed_main: Option<&CommitSha>,
        conflict: Option<Value>,
        code: Option<&str>,
    ) -> Result<(), BaseUpdateError> {
        let mut tx = self.transaction().await?;
        sqlx::query("SELECT id FROM proposals WHERE organization_id=$1 AND id=$2 FOR UPDATE")
            .bind(l.organization)
            .bind(l.proposal)
            .execute(&mut *tx)
            .await?;
        self.current_lease(&mut tx, l).await?;
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO proposal_base_update_results(operation_id,disposition,new_head_sha,observed_main_sha,conflict_manifest,request_hash,fence_worker,fence_attempt,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(l.operation).bind(disposition).bind(new_head.map(CommitSha::as_str)).bind(observed_main.map(CommitSha::as_str)).bind(conflict.clone()).bind(&l.request_hash).bind(l.worker).bind(l.attempt).bind(audit).bind(event).execute(&mut *tx).await?;
        if disposition == "UPDATED" {
            let updated = sqlx::query("UPDATE proposals SET head_sha=$3,base_sha=$4,target_sha=$5,version=version+1,active_review_snapshot_id=NULL,state=CASE WHEN state='APPROVED' THEN 'IN_REVIEW' ELSE state END,updated_at=clock_timestamp() WHERE organization_id=$1 AND id=$2 AND head_sha=$6 AND target_sha=$7 AND version=$8 AND state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')")
                .bind(l.organization).bind(l.proposal).bind(new_head.map(CommitSha::as_str)).bind(&l.target).bind(observed_main.map(CommitSha::as_str)).bind(&l.head).bind(&l.target).bind(l.proposal_version).execute(&mut *tx).await?.rows_affected();
            if updated != 1 {
                return Err(BaseUpdateError::Stale);
            }
        }
        let state = if disposition == "UPDATED" {
            "SUCCEEDED"
        } else {
            "FAILED"
        };
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_BASE_UPDATE_RESOLVED',$4,$5,$6,$7,$8)")
            .bind(audit).bind(l.organization).bind(l.actor).bind(l.proposal).bind(&l.head).bind(new_head.map(CommitSha::as_str).or(observed_main.map(CommitSha::as_str))).bind(l.operation).bind(disposition).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_BASE_UPDATE_RESOLVED',$3,jsonb_build_object('operation_id',$4,'disposition',$5,'new_head_sha',$6,'observed_main_sha',$7,'conflicts',$8))")
            .bind(event).bind(l.organization).bind(l.proposal).bind(l.operation).bind(disposition).bind(new_head.map(CommitSha::as_str)).bind(observed_main.map(CommitSha::as_str)).bind(conflict.unwrap_or(Value::Null)).execute(&mut *tx).await?;
        sqlx::query("UPDATE jobs SET state=$2,lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('phase',$3::text,'new_head_sha',$4::text,'observed_main_sha',$5::text) WHERE id=$1 AND state='RUNNING' AND lease_owner=$6 AND attempts=$7")
            .bind(l.job).bind(state).bind(disposition).bind(new_head.map(CommitSha::as_str)).bind(observed_main.map(CommitSha::as_str)).bind(l.worker).bind(l.attempt).execute(&mut *tx).await?;
        sqlx::query("UPDATE git_operations SET state=$2,result_sha=$3,error_code=$4,updated_at=clock_timestamp() WHERE id=$1")
            .bind(l.operation).bind(state).bind(new_head.map(CommitSha::as_str)).bind(code).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

pub struct BaseUpdateWorker {
    journal: Arc<PgBaseUpdates>,
    providers: Arc<dyn BoundProviderFactory>,
    worker: Uuid,
    timeout: Duration,
}
#[derive(Debug, PartialEq, Eq)]
pub enum BaseUpdateWork {
    Idle,
    Completed(Uuid, String),
    Deferred(Uuid),
}
impl BaseUpdateWorker {
    pub fn new(
        journal: Arc<PgBaseUpdates>,
        providers: Arc<dyn BoundProviderFactory>,
        timeout: Duration,
    ) -> Result<Self, BaseUpdateError> {
        if !(Duration::from_secs(30)..=Duration::from_secs(900)).contains(&timeout) {
            return Err(BaseUpdateError::Invalid);
        }
        Ok(Self {
            journal,
            providers,
            worker: Uuid::new_v4(),
            timeout,
        })
    }
    pub async fn run_once(&self) -> Result<BaseUpdateWork, BaseUpdateError> {
        let Some(lease) = self.journal.claim(self.worker, 60).await? else {
            return Ok(BaseUpdateWork::Idle);
        };
        let deadline = tokio::time::Instant::now() + self.timeout;
        let result = tokio::time::timeout_at(deadline, self.execute(&lease)).await;
        match result {
            Ok(Ok(disposition)) => Ok(BaseUpdateWork::Completed(lease.job, disposition)),
            Ok(Err(_)) | Err(_) => {
                self.journal.defer(&lease, 15).await?;
                Ok(BaseUpdateWork::Deferred(lease.job))
            }
        }
    }
    async fn execute(&self, l: &BaseUpdateLease) -> Result<String, BaseUpdateError> {
        let binding = RepositoryBinding {
            repository: l.repository,
            remote_id: l
                .remote_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
            installation_id: l
                .installation_id
                .parse()
                .map_err(|_| BaseUpdateError::Unavailable)?,
        };
        let provider = self
            .providers
            .provider_bound(&binding)
            .await
            .map_err(|_| BaseUpdateError::Unavailable)?;
        let branch = BranchName::parse(&l.branch).map_err(|_| BaseUpdateError::Unavailable)?;
        let target =
            CommitSha::parse(l.target.clone()).map_err(|_| BaseUpdateError::Unavailable)?;
        let head = CommitSha::parse(l.head.clone()).map_err(|_| BaseUpdateError::Unavailable)?;
        self.journal.heartbeat(l, 60).await?;
        let main = provider
            .main_head()
            .await
            .map_err(|_| BaseUpdateError::Unavailable)?;
        let started = self.journal.has_write(l).await?;
        if started {
            let current = provider
                .branch_head(&branch)
                .await
                .map_err(|_| BaseUpdateError::Unavailable)?;
            if current != head {
                let receipt = provider.commit_receipt(&current).await;
                if receipt
                    .is_ok_and(|r| r.matches_base_update(l.operation, l.actor, &head, &target))
                {
                    let observed_main = provider
                        .main_head()
                        .await
                        .map_err(|_| BaseUpdateError::Unavailable)?;
                    self.journal
                        .resolve(
                            l,
                            "UPDATED",
                            Some(&current),
                            Some(&observed_main),
                            None,
                            None,
                        )
                        .await?;
                    return Ok("UPDATED".into());
                }
            }
            // The original write may still be in flight. Never issue a second.
            return Err(BaseUpdateError::Unavailable);
        }
        if main != target {
            self.journal
                .resolve(l, "SUPERSEDED", None, None, None, Some("BASE_ADVANCED"))
                .await?;
            return Ok("SUPERSEDED".into());
        }
        if provider
            .branch_head(&branch)
            .await
            .map_err(|_| BaseUpdateError::Unavailable)?
            != head
        {
            self.journal
                .resolve(l, "SUPERSEDED", None, None, None, Some("HEAD_CHANGED"))
                .await?;
            return Ok("SUPERSEDED".into());
        }
        self.journal.mark_started(l).await?;
        self.journal.heartbeat(l, 60).await?;
        match provider
            .merge_into_branch(l.operation, l.actor, &branch, &head, &target)
            .await
        {
            Ok(merged) => {
                let observed_main = provider
                    .main_head()
                    .await
                    .map_err(|_| BaseUpdateError::Unavailable)?;
                self.journal
                    .resolve(
                        l,
                        "UPDATED",
                        Some(&merged.head),
                        Some(&observed_main),
                        None,
                        None,
                    )
                    .await?;
                Ok("UPDATED".into())
            }
            Err(GitError::MergeConflict) => {
                let stages = match provider.merge_base(&target, &head).await {
                    Ok(base) => provider
                        .merge_conflict_stages(&base, &head, &target)
                        .await
                        .ok()
                        .flatten()
                        .map(|files| (base, files)),
                    Err(_) => None,
                };
                let files = stages
                    .as_ref()
                    .map(|(_, files)| {
                        files
                            .iter()
                            .map(|file| {
                                json!({
                                    "path": file.path.as_str(),
                                    "base_blob_sha": file.base_blob.as_ref().map(CommitSha::as_str),
                                    "ours_blob_sha": file.ours_blob.as_ref().map(CommitSha::as_str),
                                    "theirs_blob_sha": file.theirs_blob.as_ref().map(CommitSha::as_str),
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let manifest = json!({
                    "state":"CONFLICT",
                    "details_available":!files.is_empty(),
                    "base_sha":stages.as_ref().map(|(base, _)| base.as_str()),
                    "ours_sha":head.as_str(),
                    "theirs_sha":target.as_str(),
                    "files":files,
                });
                self.journal
                    .resolve(
                        l,
                        "CONFLICT",
                        None,
                        None,
                        Some(manifest),
                        Some("BASE_UPDATE_CONFLICT"),
                    )
                    .await?;
                Ok("CONFLICT".into())
            }
            Err(GitError::HeadMismatch) => {
                self.journal
                    .resolve(l, "NOT_UPDATED", None, None, None, Some("HEAD_CHANGED"))
                    .await?;
                Ok("NOT_UPDATED".into())
            }
            Err(_) => Err(BaseUpdateError::Unavailable),
        }
    }
    pub async fn run(self, mut stopped: watch::Receiver<bool>) {
        loop {
            if *stopped.borrow() {
                break;
            }
            match self.run_once().await {
                Ok(BaseUpdateWork::Idle) => tokio::time::sleep(Duration::from_millis(500)).await,
                Ok(_) => {}
                Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
            }
            if stopped.changed().await.is_err() {
                break;
            }
        }
    }
}

fn request_hash(actor: Uuid, proposal: Uuid, request: &BaseUpdateRequest) -> String {
    let mut h = Sha256::new();
    h.update(b"specspace-base-update-v1\0");
    h.update(actor.as_bytes());
    h.update(proposal.as_bytes());
    for value in [&request.expected_head, &request.expected_target] {
        h.update((value.len() as u64).to_be_bytes());
        h.update(value.as_bytes());
    }
    format!("{:x}", h.finalize())
}

async fn read_conflict_stage(
    provider: &dyn GitProvider,
    path: &specspace_domain::RepositoryPath,
    commit: &CommitSha,
    file: &Value,
    blob_key: &str,
) -> Result<Option<String>, BaseUpdateError> {
    match file.get(blob_key) {
        Some(Value::Null) => return Ok(None),
        Some(Value::String(sha)) if CommitSha::parse(sha.clone()).is_ok() => {}
        _ => return Err(BaseUpdateError::ConflictStageMissing),
    }
    let bytes = provider
        .read_bytes(commit, path, 2 * 1024 * 1024)
        .await
        .map_err(|_| BaseUpdateError::Unavailable)?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| BaseUpdateError::ConflictStageUnsupported)
}

fn provider_error(_: GitError) -> BaseUpdateError {
    BaseUpdateError::Unavailable
}
