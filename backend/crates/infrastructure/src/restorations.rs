//! Reserve an inverse proposal from an immutable merge receipt. Provider reads
//! happen before this short transaction; the worker repeats every Git check.
use crate::{merges::RestorationSource, proposals::CreationTicket};
use sha2::{Digest, Sha256};
use specspace_application::proposal::IdempotencyKey;
use specspace_domain::BranchName;
use specspace_git_adapter::CommitSha;
use sqlx::{FromRow, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum RestorationError {
    Invalid,
    NotFound,
    Forbidden,
    Stale,
    BranchTaken,
    IdempotencyMismatch,
    Unavailable,
}

#[derive(FromRow)]
struct Existing {
    request_hash: String,
    proposal_id: Uuid,
    number: i64,
    operation_id: Uuid,
    job_id: Uuid,
}
impl Existing {
    fn ticket(self, request_hash: &str) -> Result<CreationTicket, RestorationError> {
        if self.request_hash != request_hash {
            return Err(RestorationError::IdempotencyMismatch);
        }
        Ok(CreationTicket {
            proposal_id: self.proposal_id,
            number: self.number,
            operation_id: self.operation_id,
            job_id: self.job_id,
        })
    }
}

pub struct PgRestorations {
    pool: PgPool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RestorationJournalError {
    Unavailable,
    InvalidLease,
    InvalidJob,
    LeaseLost,
    AccessRevoked,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RestorationRecoveryError {
    Unavailable,
    Invalid,
    NotFound,
    Forbidden,
    Stale,
    Busy,
    Quota,
    IdempotencyMismatch,
}

#[derive(serde::Serialize)]
pub struct RestorationRecoveryAccepted {
    pub proposal_id: Uuid,
    pub request_id: Uuid,
    pub replayed: bool,
}
impl From<sqlx::Error> for RestorationJournalError {
    fn from(_: sqlx::Error) -> Self {
        Self::Unavailable
    }
}

pub struct RestorationLease {
    pub id: Uuid,
    pub attempts: i32,
    pub worker: Uuid,
    organization: Uuid,
    operation: Uuid,
    proposal: Uuid,
    repository: Uuid,
    actor: Uuid,
    branch: BranchName,
    merged_commit: CommitSha,
    before_commit: CommitSha,
    expected_main: CommitSha,
    plan_fingerprint: String,
    request_hash: String,
    remote_id: String,
    installation_id: String,
    phase: Option<String>,
    verified_commit: Option<CommitSha>,
}
impl RestorationLease {
    pub fn operation(&self) -> Uuid {
        self.operation
    }
    pub fn proposal(&self) -> Uuid {
        self.proposal
    }
    pub fn repository(&self) -> Uuid {
        self.repository
    }
    pub fn actor(&self) -> Uuid {
        self.actor
    }
    pub fn branch(&self) -> &BranchName {
        &self.branch
    }
    pub fn merged_commit(&self) -> &CommitSha {
        &self.merged_commit
    }
    pub fn before_commit(&self) -> &CommitSha {
        &self.before_commit
    }
    pub fn expected_main(&self) -> &CommitSha {
        &self.expected_main
    }
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }
    pub fn phase(&self) -> Option<&str> {
        self.phase.as_deref()
    }
    pub fn verified_commit(&self) -> Option<&CommitSha> {
        self.verified_commit.as_ref()
    }
}

#[derive(FromRow)]
struct RawLease {
    operation_id: Uuid,
    organization_id: Uuid,
    proposal_id: Uuid,
    repository_id: Uuid,
    actor_id: Uuid,
    branch: String,
    merge_sha: String,
    parent_sha: String,
    main_sha: String,
    plan_fingerprint: String,
    request_hash: String,
    remote_id: String,
    installation_id: String,
    operation_state: String,
    phase: Option<String>,
    verified_commit: Option<String>,
}
impl RawLease {
    fn build(
        self,
        job: &crate::LeasedJob,
        worker: Uuid,
    ) -> Result<RestorationLease, RestorationJournalError> {
        if job.operation_id != Some(self.operation_id)
            || !matches!(
                self.operation_state.as_str(),
                "PENDING" | "RUNNING" | "UNKNOWN"
            )
            || self.phase.as_deref().is_some_and(|phase| {
                !matches!(
                    phase,
                    "BRANCH_STARTED" | "BRANCH_READY" | "COMMIT_STARTED" | "COMMIT_VERIFIED"
                )
            })
            || ((self.phase.as_deref() == Some("COMMIT_VERIFIED"))
                != self.verified_commit.is_some())
        {
            return Err(RestorationJournalError::InvalidJob);
        }
        Ok(RestorationLease {
            id: job.id,
            attempts: job.attempts,
            worker,
            organization: self.organization_id,
            operation: self.operation_id,
            proposal: self.proposal_id,
            repository: self.repository_id,
            actor: self.actor_id,
            branch: BranchName::parse(self.branch)
                .map_err(|_| RestorationJournalError::InvalidJob)?,
            merged_commit: CommitSha::parse(self.merge_sha)
                .map_err(|_| RestorationJournalError::InvalidJob)?,
            before_commit: CommitSha::parse(self.parent_sha)
                .map_err(|_| RestorationJournalError::InvalidJob)?,
            expected_main: CommitSha::parse(self.main_sha)
                .map_err(|_| RestorationJournalError::InvalidJob)?,
            plan_fingerprint: self.plan_fingerprint,
            request_hash: self.request_hash,
            remote_id: self.remote_id,
            installation_id: self.installation_id,
            phase: self.phase,
            verified_commit: self
                .verified_commit
                .map(CommitSha::parse)
                .transpose()
                .map_err(|_| RestorationJournalError::InvalidJob)?,
        })
    }
}
impl PgRestorations {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Extend observation attempts for a stopped commit write. The phase marker
    /// remains immutable and the worker cannot authorize another commit write.
    pub async fn recover_unknown(
        &self,
        actor: Uuid,
        proposal: Uuid,
        request_id: Uuid,
    ) -> Result<RestorationRecoveryAccepted, RestorationRecoveryError> {
        if actor.is_nil() || proposal.is_nil() || request_id.is_nil() {
            return Err(RestorationRecoveryError::Invalid);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| RestorationRecoveryError::Unavailable)?;
        let access:Option<(Uuid,String)>=sqlx::query_as("SELECT p.organization_id,m.role FROM proposals p JOIN memberships m ON m.organization_id=p.organization_id JOIN users u ON u.id=m.user_id WHERE p.id=$1 AND u.id=$2 AND u.status='ACTIVE' FOR UPDATE OF p FOR SHARE OF m,u")
            .bind(proposal).bind(actor).fetch_optional(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        let (org, role) = access.ok_or(RestorationRecoveryError::NotFound)?;
        if role != "ADMIN" {
            return Err(RestorationRecoveryError::Forbidden);
        }
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(org)
            .execute(&mut *tx)
            .await
            .map_err(|_| RestorationRecoveryError::Unavailable)?;
        if let Some(old_proposal)=sqlx::query_scalar::<_,Uuid>("SELECT proposal_id FROM restoration_recoveries WHERE organization_id=$1 AND request_id=$2")
            .bind(org).bind(request_id).fetch_optional(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)? {
            if old_proposal!=proposal { return Err(RestorationRecoveryError::IdempotencyMismatch); }
            tx.commit().await.map_err(|_|RestorationRecoveryError::Unavailable)?;
            return Ok(RestorationRecoveryAccepted{proposal_id:proposal,request_id,replayed:true});
        }
        let (op,job,hash):(Uuid,Uuid,String)=sqlx::query_as("SELECT x.operation_id,x.job_id,x.request_hash FROM proposal_restorations x WHERE x.organization_id=$1 AND x.proposal_id=$2")
            .bind(org).bind(proposal).fetch_optional(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?.ok_or(RestorationRecoveryError::NotFound)?;
        let (state,op_state,attempts,max,started):(String,String,i32,i32,bool)=sqlx::query_as("SELECT j.state,o.state,j.attempts,j.max_attempts,EXISTS(SELECT 1 FROM restoration_writes w WHERE w.operation_id=o.id AND w.phase='COMMIT_STARTED') FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE j.id=$1 AND o.id=$2 FOR UPDATE OF j,o")
            .bind(job).bind(op).fetch_one(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        if state != "FAILED" {
            return Err(RestorationRecoveryError::Busy);
        }
        if op_state != "UNKNOWN" || !started {
            return Err(RestorationRecoveryError::Stale);
        }
        let allowed:bool=sqlx::query_scalar("SELECT count(*)<12 AND count(*) FILTER(WHERE actor_id=$2)<2 FROM restoration_recoveries WHERE organization_id=$1 AND created_at>clock_timestamp()-interval '10 minutes'")
            .bind(org).bind(actor).fetch_one(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        if !allowed {
            return Err(RestorationRecoveryError::Quota);
        }
        let new_max = max
            .checked_add(8)
            .ok_or(RestorationRecoveryError::Invalid)?;
        sqlx::query("INSERT INTO restoration_recoveries(organization_id,request_id,proposal_id,operation_id,actor_id,request_hash,previous_attempts,previous_max_attempts,max_attempts) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(org).bind(request_id).bind(proposal).bind(op).bind(actor).bind(&hash).bind(attempts).bind(max).bind(new_max).execute(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_RESTORATION_RECOVERY_QUEUED',$4,$5,$6,'OBSERVE_STARTED')")
            .bind(Uuid::new_v4()).bind(org).bind(actor).bind(proposal).bind(request_id.to_string()).bind(op).execute(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        sqlx::query("UPDATE jobs SET state='QUEUED',max_attempts=$2,available_at=clock_timestamp(),result=jsonb_build_object('phase','RECONCILIATION_REQUIRED','error_code','ADMIN_RECOVERY_REQUESTED') WHERE id=$1 AND state='FAILED' AND attempts=$3 AND max_attempts=$4")
            .bind(job).bind(new_max).bind(attempts).bind(max).execute(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        sqlx::query("UPDATE git_operations SET error_code='ADMIN_RECOVERY_REQUESTED',updated_at=clock_timestamp() WHERE id=$1 AND state='UNKNOWN'")
            .bind(op).execute(&mut *tx).await.map_err(|_|RestorationRecoveryError::Unavailable)?;
        tx.commit()
            .await
            .map_err(|_| RestorationRecoveryError::Unavailable)?;
        Ok(RestorationRecoveryAccepted {
            proposal_id: proposal,
            request_id,
            replayed: false,
        })
    }

    pub async fn claim(
        &self,
        worker: Uuid,
        seconds: i32,
    ) -> Result<Option<RestorationLease>, RestorationJournalError> {
        if !(1..=3600).contains(&seconds) || worker.is_nil() {
            return Err(RestorationJournalError::InvalidLease);
        }
        let mut tx = self.pool.begin().await?;
        let job = sqlx::query_as::<_, crate::LeasedJob>(
            "WITH candidate AS (SELECT id FROM jobs WHERE kind='RESTORE_PROPOSAL' AND attempts<max_attempts AND ((state='QUEUED' AND available_at<=clock_timestamp()) OR (state='RUNNING' AND leased_until<=clock_timestamp())) ORDER BY created_at,id FOR UPDATE SKIP LOCKED LIMIT 1) UPDATE jobs SET state='RUNNING',lease_owner=$1,leased_until=clock_timestamp()+make_interval(secs=>$2),heartbeat_at=clock_timestamp(),attempts=attempts+1 FROM candidate WHERE jobs.id=candidate.id RETURNING jobs.id,organization_id,operation_id,kind,payload,attempts",
        )
        .bind(worker)
        .bind(f64::from(seconds))
        .fetch_optional(&mut *tx)
        .await?;
        let Some(job) = job else {
            tx.commit().await?;
            return Ok(None);
        };
        let raw = sqlx::query_as::<_, RawLease>(
            "SELECT x.operation_id,x.organization_id,x.proposal_id,x.repository_id,x.actor_id,x.branch,x.source_merge_sha AS merge_sha,x.source_parent_sha AS parent_sha,x.expected_main_sha AS main_sha,x.plan_fingerprint,x.request_hash,x.remote_id,x.installation_id,o.state AS operation_state,w.phase,w.commit_sha AS verified_commit FROM proposal_restorations x JOIN git_operations o ON o.id=x.operation_id AND o.organization_id=x.organization_id AND o.kind='REVERT' JOIN proposals p ON p.id=x.proposal_id AND p.organization_id=x.organization_id JOIN repositories r ON r.id=x.repository_id AND r.organization_id=x.organization_id JOIN jobs j ON j.id=x.job_id AND j.organization_id=x.organization_id LEFT JOIN LATERAL (SELECT phase,commit_sha FROM restoration_writes WHERE operation_id=x.operation_id ORDER BY CASE phase WHEN 'BRANCH_STARTED' THEN 1 WHEN 'BRANCH_READY' THEN 2 WHEN 'COMMIT_STARTED' THEN 3 WHEN 'COMMIT_VERIFIED' THEN 4 END DESC LIMIT 1) w ON true WHERE j.id=$1 AND j.organization_id=$2 AND j.kind='RESTORE_PROPOSAL' AND j.payload=jsonb_build_object('operation_id',o.id) AND p.state='PROVISIONING' AND p.branch=x.branch AND p.repository_id=x.repository_id AND r.provider='GITHUB' AND r.default_branch='main' FOR UPDATE OF o,p",
        )
        .bind(job.id)
        .bind(job.organization_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(raw) = raw else {
            sqlx::query("UPDATE git_operations SET state=CASE WHEN state='PENDING' THEN 'FAILED' ELSE 'UNKNOWN' END,error_code='INVALID_RESTORATION_JOB',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state IN ('PENDING','RUNNING','UNKNOWN')")
                .bind(job.operation_id).bind(job.organization_id).execute(&mut *tx).await?;
            sqlx::query("UPDATE jobs SET state='FAILED',lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('error_code','INVALID_RESTORATION_JOB','phase','PREFLIGHT') WHERE id=$1 AND state='RUNNING' AND lease_owner=$2")
                .bind(job.id).bind(worker).execute(&mut *tx).await?;
            tx.commit().await?;
            return Err(RestorationJournalError::InvalidJob);
        };
        let operation_state = raw.operation_state.clone();
        let lease = match raw.build(&job, worker) {
            Ok(lease) => lease,
            Err(error) => {
                sqlx::query("UPDATE git_operations SET state=CASE WHEN state='PENDING' THEN 'FAILED' ELSE 'UNKNOWN' END,error_code='INVALID_RESTORATION_JOB',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state IN ('PENDING','RUNNING','UNKNOWN')")
                    .bind(job.operation_id).bind(job.organization_id).execute(&mut *tx).await?;
                sqlx::query("UPDATE jobs SET state='FAILED',lease_owner=NULL,leased_until=NULL,result=jsonb_build_object('error_code','INVALID_RESTORATION_JOB','phase','PREFLIGHT') WHERE id=$1 AND state='RUNNING' AND lease_owner=$2")
                    .bind(job.id).bind(worker).execute(&mut *tx).await?;
                tx.commit().await?;
                return Err(error);
            }
        };
        if lease.phase.is_some() && operation_state == "RUNNING" {
            sqlx::query("UPDATE git_operations SET state='UNKNOWN',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state='RUNNING'")
                .bind(lease.operation).bind(lease.organization).execute(&mut *tx).await?;
        } else if lease.phase.is_some() && operation_state == "PENDING" {
            sqlx::query("UPDATE git_operations SET state='RUNNING',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state='PENDING'")
                .bind(lease.operation).bind(lease.organization).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(Some(lease))
    }

    pub async fn heartbeat(
        &self,
        lease: &RestorationLease,
        seconds: i32,
    ) -> Result<(), RestorationJournalError> {
        if !(1..=3600).contains(&seconds) {
            return Err(RestorationJournalError::InvalidLease);
        }
        let changed = sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()+make_interval(secs=>$4),heartbeat_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND lease_owner=$3 AND kind='RESTORE_PROPOSAL' AND state='RUNNING' AND leased_until>clock_timestamp()")
            .bind(lease.id).bind(lease.organization).bind(lease.worker).bind(f64::from(seconds))
            .execute(&self.pool).await?.rows_affected();
        fenced(changed)
    }

    pub async fn authorize(&self, lease: &RestorationLease) -> Result<(), RestorationJournalError> {
        let mut connection = self.pool.acquire().await?;
        eligible(&mut connection, lease).await
    }

    pub async fn begin_branch(
        &self,
        lease: &RestorationLease,
    ) -> Result<(), RestorationJournalError> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        if lease.phase.is_some() {
            return Err(RestorationJournalError::InvalidJob);
        }
        let changed = sqlx::query("UPDATE git_operations SET state='RUNNING',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state='PENDING'")
            .bind(lease.operation).bind(lease.organization).execute(&mut *tx).await?.rows_affected();
        fenced(changed)?;
        insert_write(&mut tx, lease, "BRANCH_STARTED", None, None).await?;
        audit(
            &mut tx,
            lease,
            "PROPOSAL_RESTORATION_BRANCH_STARTED",
            "RUNNING",
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn branch_ready(
        &self,
        lease: &RestorationLease,
    ) -> Result<(), RestorationJournalError> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        insert_write(
            &mut tx,
            lease,
            "BRANCH_READY",
            Some(&lease.expected_main),
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn begin_commit(
        &self,
        lease: &RestorationLease,
    ) -> Result<(), RestorationJournalError> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        let phase: Option<String> = sqlx::query_scalar("SELECT phase FROM restoration_writes WHERE operation_id=$1 ORDER BY CASE phase WHEN 'BRANCH_STARTED' THEN 1 WHEN 'BRANCH_READY' THEN 2 WHEN 'COMMIT_STARTED' THEN 3 WHEN 'COMMIT_VERIFIED' THEN 4 END DESC LIMIT 1")
            .bind(lease.operation).fetch_optional(&mut *tx).await?;
        match phase.as_deref() {
            Some("BRANCH_READY") => {
                insert_write(
                    &mut tx,
                    lease,
                    "COMMIT_STARTED",
                    Some(&lease.expected_main),
                    None,
                )
                .await?
            }
            Some("COMMIT_STARTED") => {
                sqlx::query("UPDATE git_operations SET state='RUNNING',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state IN ('PENDING','UNKNOWN')")
                    .bind(lease.operation).bind(lease.organization).execute(&mut *tx).await?;
            }
            _ => return Err(RestorationJournalError::InvalidJob),
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn commit_verified(
        &self,
        lease: &RestorationLease,
        commit: &CommitSha,
    ) -> Result<(), RestorationJournalError> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        insert_write(
            &mut tx,
            lease,
            "COMMIT_VERIFIED",
            Some(&lease.expected_main),
            Some(commit),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn complete(
        &self,
        lease: &RestorationLease,
        commit: &CommitSha,
        committed_at: &str,
    ) -> Result<(), RestorationJournalError> {
        let mut tx = self.pool.begin().await?;
        lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        let changed = sqlx::query("UPDATE git_operations SET state='SUCCEEDED',result_sha=$3,error_code=NULL,updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state IN ('RUNNING','UNKNOWN') AND request_hash=$4")
            .bind(lease.operation).bind(lease.organization).bind(commit.as_str()).bind(&lease.request_hash)
            .execute(&mut *tx).await?.rows_affected();
        fenced(changed)?;
        let version: Option<i64> = sqlx::query_scalar("UPDATE proposals SET state='DRAFT',head_sha=$3,version=version+1,updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND repository_id=$4 AND state='PROVISIONING' AND base_sha=$5 AND target_sha=$5 AND head_sha IS NULL RETURNING version")
            .bind(lease.proposal).bind(lease.organization).bind(commit.as_str()).bind(lease.repository).bind(lease.expected_main.as_str())
            .fetch_optional(&mut *tx).await?;
        let version = version.ok_or(RestorationJournalError::InvalidJob)?;
        let audit_id = Uuid::new_v4();
        let event_id = Uuid::new_v4();
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_RESTORATION_COMPLETED',$4,$5,$6,$7,'VERIFIED')")
            .bind(audit_id).bind(lease.organization).bind(lease.actor).bind(lease.proposal).bind(lease.expected_main.as_str()).bind(commit.as_str()).bind(lease.operation)
            .execute(&mut *tx).await?;
        let result = serde_json::json!({"proposal_id":lease.proposal,"branch":lease.branch.as_str(),"head_sha":commit.as_str(),"proposal_version":version,"committed_at":committed_at,"phase":"READY","reconciled":lease.phase.is_some()});
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_RESTORATION_COMPLETED',$3,$4)")
            .bind(event_id).bind(lease.organization).bind(lease.proposal).bind(&result)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO restoration_results(operation_id,commit_sha,request_hash,fence_worker,fence_attempt,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(lease.operation).bind(commit.as_str()).bind(&lease.request_hash).bind(lease.worker).bind(lease.attempts).bind(audit_id).bind(event_id)
            .execute(&mut *tx).await?;
        let changed = sqlx::query("UPDATE jobs SET state='SUCCEEDED',result=$4,lease_owner=NULL,leased_until=NULL WHERE id=$1 AND organization_id=$2 AND lease_owner=$3 AND kind='RESTORE_PROPOSAL' AND state='RUNNING' AND leased_until>clock_timestamp()")
            .bind(lease.id).bind(lease.organization).bind(lease.worker).bind(&result)
            .execute(&mut *tx).await?.rows_affected();
        fenced(changed)?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn fail(
        &self,
        lease: &RestorationLease,
        code: &'static str,
        retry_after: Option<u32>,
        uncertain: bool,
    ) -> Result<bool, RestorationJournalError> {
        if retry_after.is_some_and(|seconds| !(1..=86400).contains(&seconds)) {
            return Err(RestorationJournalError::InvalidLease);
        }
        let mut tx = self.pool.begin().await?;
        let (attempts, max_attempts) = lock_job(&mut tx, lease).await?;
        eligible(&mut tx, lease).await?;
        let commit_started: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM restoration_writes WHERE operation_id=$1 AND phase='COMMIT_STARTED')")
            .bind(lease.operation).fetch_one(&mut *tx).await?;
        // Once a commit marker exists, every subsequent attempt is observation
        // only. Provider read failures and missing receipts must keep the job
        // retryable until the configured limit; exhaustion remains UNKNOWN for
        // explicit operator recovery, never FAILED as if no write occurred.
        let retry = retry_after.is_some() && attempts < max_attempts;
        let keep_unknown = uncertain || commit_started;
        let operation_state = if keep_unknown {
            "UNKNOWN"
        } else if retry {
            "PENDING"
        } else {
            "FAILED"
        };
        sqlx::query("UPDATE git_operations SET state=$3,error_code=$4,updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND kind='REVERT' AND state IN ('PENDING','RUNNING','UNKNOWN')")
            .bind(lease.operation).bind(lease.organization).bind(operation_state).bind(code)
            .execute(&mut *tx).await?;
        let result = serde_json::json!({"error_code":code,"phase":if keep_unknown { "RECONCILIATION_REQUIRED" } else { "PREFLIGHT" },"proposal_id":lease.proposal});
        let changed = sqlx::query("UPDATE jobs SET state=$4,result=$5,available_at=clock_timestamp()+make_interval(secs=>$6),lease_owner=NULL,leased_until=NULL WHERE id=$1 AND organization_id=$2 AND lease_owner=$3 AND kind='RESTORE_PROPOSAL' AND state='RUNNING' AND leased_until>clock_timestamp()")
            .bind(lease.id).bind(lease.organization).bind(lease.worker)
            .bind(if retry { "QUEUED" } else { "FAILED" }).bind(&result)
            .bind(f64::from(retry_after.unwrap_or(1))).execute(&mut *tx).await?.rows_affected();
        fenced(changed)?;
        audit(
            &mut tx,
            lease,
            "PROPOSAL_RESTORATION_FAILED",
            operation_state,
        )
        .await?;
        tx.commit().await?;
        Ok(retry)
    }

    /// Idempotent replay is checked before mutable provider refs, after current
    /// actor access has been revalidated.
    pub async fn existing(
        &self,
        actor: Uuid,
        source: &RestorationSource,
        expected_main: &CommitSha,
        plan_fingerprint: &str,
        key: &IdempotencyKey,
    ) -> Result<Option<CreationTicket>, RestorationError> {
        let scope: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT r.organization_id,m.role FROM repositories r JOIN memberships m ON m.organization_id=r.organization_id JOIN users u ON u.id=m.user_id WHERE r.id=$1 AND m.user_id=$2 AND u.status='ACTIVE'",
        )
        .bind(source.repository_id)
        .bind(actor)
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        let (organization, role) = scope.ok_or(RestorationError::NotFound)?;
        if organization != source.organization_id {
            return Err(RestorationError::NotFound);
        }
        if role == "READER" {
            return Err(RestorationError::Forbidden);
        }
        let request_hash = request_hash(
            actor,
            source,
            &CommitSha::parse(&source.merge_parent_sha).map_err(|_| RestorationError::Invalid)?,
            expected_main,
            plan_fingerprint,
        );
        let existing = sqlx::query_as::<_, Existing>(
            "SELECT o.request_hash,p.id AS proposal_id,p.number,o.id AS operation_id,j.id AS job_id FROM proposal_restorations x JOIN git_operations o ON o.id=x.operation_id AND o.organization_id=x.organization_id JOIN proposals p ON p.id=x.proposal_id AND p.organization_id=x.organization_id JOIN jobs j ON j.id=x.job_id AND j.organization_id=x.organization_id WHERE x.organization_id=$1 AND x.actor_id=$2 AND x.idempotency_key=$3 AND j.kind='RESTORE_PROPOSAL'",
        )
        .bind(organization)
        .bind(actor)
        .bind(key.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(unavailable)?;
        existing
            .map(|existing| existing.ticket(&request_hash))
            .transpose()
    }

    pub async fn reserve(
        &self,
        actor: Uuid,
        source: &RestorationSource,
        before_sha: &CommitSha,
        expected_main: &CommitSha,
        plan_fingerprint: &str,
        key: &IdempotencyKey,
    ) -> Result<CreationTicket, RestorationError> {
        if actor.is_nil()
            || source.repository_id.is_nil()
            || source.organization_id.is_nil()
            || source.source_operation_id.is_nil()
            || CommitSha::parse(&source.merge_commit_sha).is_err()
            || CommitSha::parse(&source.merge_parent_sha).is_err()
            || CommitSha::parse(&source.observed_main_sha).is_err()
            || plan_fingerprint.len() != 64
            || !plan_fingerprint
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(RestorationError::Invalid);
        }
        let request_hash = request_hash(actor, source, before_sha, expected_main, plan_fingerprint);
        let mut tx = self.pool.begin().await.map_err(unavailable)?;
        let scope: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT r.organization_id,m.role FROM repositories r JOIN memberships m ON m.organization_id=r.organization_id JOIN users u ON u.id=m.user_id WHERE r.id=$1 AND m.user_id=$2 AND u.status='ACTIVE' FOR SHARE OF r,m,u",
        )
        .bind(source.repository_id)
        .bind(actor)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (organization, role) = scope.ok_or(RestorationError::NotFound)?;
        if organization != source.organization_id {
            return Err(RestorationError::NotFound);
        }
        if role == "READER" {
            return Err(RestorationError::Forbidden);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("restore:{organization}:{actor}:{}", key.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let existing = sqlx::query_as::<_, Existing>(
            "SELECT o.request_hash,p.id AS proposal_id,p.number,o.id AS operation_id,j.id AS job_id FROM proposal_restorations x JOIN git_operations o ON o.id=x.operation_id AND o.organization_id=x.organization_id JOIN proposals p ON p.id=x.proposal_id AND p.organization_id=x.organization_id JOIN jobs j ON j.id=x.job_id AND j.organization_id=x.organization_id WHERE x.organization_id=$1 AND x.actor_id=$2 AND x.idempotency_key=$3 AND j.kind='RESTORE_PROPOSAL'",
        )
        .bind(organization)
        .bind(actor)
        .bind(key.as_str())
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(existing) = existing {
            let ticket = existing.ticket(&request_hash)?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(ticket);
        }
        let current_source: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM merge_results x JOIN merge_intents i ON i.operation_id=x.operation_id JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=$4 JOIN users u ON u.id=m.user_id WHERE x.operation_id=$1 AND i.organization_id=$2 AND i.repository_id=$3 AND x.disposition='MERGED' AND x.merge_commit_sha=$5 AND i.expected_target=$6 AND p.id=$7 AND p.team_id=$8 AND p.state='MERGED' AND r.provider='GITHUB' AND r.default_branch='main' AND ltrim(r.remote_id,'0+')=$9 AND ltrim(r.installation_id,'0+')=$10 AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE')",
        )
        .bind(source.source_operation_id)
        .bind(organization)
        .bind(source.repository_id)
        .bind(actor)
        .bind(&source.merge_commit_sha)
        .bind(before_sha.as_str())
        .bind(source.merged_proposal_id)
        .bind(source.team_id)
        .bind(&source.remote_id)
        .bind(&source.installation_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if !current_source {
            return Err(RestorationError::Stale);
        }
        let team: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM teams WHERE id=$1 AND organization_id=$2 FOR SHARE")
                .bind(source.team_id)
                .bind(organization)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        if team.is_none() {
            return Err(RestorationError::Stale);
        }
        let number: i64 =
            sqlx::query_scalar("SELECT nextval(pg_get_serial_sequence('proposals','number'))")
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        let branch_text = format!("change/{number}-revert");
        let branch = BranchName::parse(branch_text).map_err(|_| RestorationError::Invalid)?;
        let proposal = Uuid::new_v4();
        let operation = Uuid::new_v4();
        let job = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        let title = inverse_title(source.proposal_number, &source.title);
        let description = format!(
            "Inverse proposal for merged proposal #{}. Reverses merge {} using the pinned parent tree and the verified main snapshot.",
            source.proposal_number, source.merge_commit_sha
        );
        sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,description,ui_impact,ui_impact_reason,initial_mode,links,number,base_sha,target_sha) OVERRIDING SYSTEM VALUE VALUES($1,$2,$3,$4,$5,$6,$6,$7,$8,'UNDECIDED',NULL,'manual','[]'::jsonb,$9,$10,$10)")
            .bind(proposal).bind(organization).bind(source.repository_id).bind(title).bind(branch.as_str()).bind(actor).bind(source.team_id).bind(description).bind(number).bind(expected_main.as_str())
            .execute(&mut *tx).await.map_err(reservation_error)?;
        sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha) VALUES($1,$2,$3,$4,'REVERT',$5,$6,$7)")
            .bind(operation).bind(organization).bind(proposal).bind(actor).bind(key.as_str()).bind(&request_hash).bind(expected_main.as_str())
            .execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO jobs(id,organization_id,operation_id,kind,payload) VALUES($1,$2,$3,'RESTORE_PROPOSAL',$4)")
            .bind(job).bind(organization).bind(operation).bind(serde_json::json!({"operation_id":operation}))
            .execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'PROPOSAL_RESTORATION_RESERVED',$4,$5,$6,$7,'PENDING')")
            .bind(audit).bind(organization).bind(actor).bind(proposal).bind(source.merge_commit_sha.as_str()).bind(expected_main.as_str()).bind(operation)
            .execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_RESTORATION_RESERVED',$3,$4)")
            .bind(event).bind(organization).bind(proposal).bind(serde_json::json!({"job_id":job,"operation_id":operation}))
            .execute(&mut *tx).await.map_err(unavailable)?;
        sqlx::query("INSERT INTO proposal_restorations(operation_id,job_id,organization_id,proposal_id,repository_id,actor_id,source_merge_operation_id,source_merge_sha,source_parent_sha,expected_main_sha,plan_fingerprint,request_hash,idempotency_key,branch,remote_id,installation_id,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)")
            .bind(operation).bind(job).bind(organization).bind(proposal).bind(source.repository_id).bind(actor).bind(source.source_operation_id).bind(&source.merge_commit_sha).bind(before_sha.as_str()).bind(expected_main.as_str()).bind(plan_fingerprint).bind(&request_hash).bind(key.as_str()).bind(branch.as_str()).bind(&source.remote_id).bind(&source.installation_id).bind(audit).bind(event)
            .execute(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(CreationTicket {
            proposal_id: proposal,
            number,
            operation_id: operation,
            job_id: job,
        })
    }
}

fn fenced(rows: u64) -> Result<(), RestorationJournalError> {
    if rows == 1 {
        Ok(())
    } else {
        Err(RestorationJournalError::LeaseLost)
    }
}

async fn lock_job(
    tx: &mut Transaction<'_, Postgres>,
    lease: &RestorationLease,
) -> Result<(i32, i32), RestorationJournalError> {
    sqlx::query_as("SELECT attempts,max_attempts FROM jobs WHERE id=$1 AND organization_id=$2 AND lease_owner=$3 AND kind='RESTORE_PROPOSAL' AND state='RUNNING' AND leased_until>clock_timestamp() FOR UPDATE")
        .bind(lease.id).bind(lease.organization).bind(lease.worker).fetch_optional(&mut **tx).await?
        .ok_or(RestorationJournalError::LeaseLost)
}

async fn eligible(
    connection: &mut sqlx::PgConnection,
    lease: &RestorationLease,
) -> Result<(), RestorationJournalError> {
    let found: Option<Uuid> = sqlx::query_scalar("SELECT p.id FROM proposal_restorations x JOIN proposals p ON p.id=x.proposal_id AND p.organization_id=x.organization_id JOIN repositories r ON r.id=x.repository_id AND r.organization_id=x.organization_id JOIN memberships m ON m.organization_id=x.organization_id AND m.user_id=x.actor_id JOIN users u ON u.id=m.user_id JOIN git_operations o ON o.id=x.operation_id AND o.organization_id=x.organization_id JOIN merge_results mr ON mr.operation_id=x.source_merge_operation_id AND mr.merge_commit_sha=x.source_merge_sha AND mr.disposition='MERGED' WHERE x.operation_id=$1 AND x.organization_id=$2 AND x.proposal_id=$3 AND x.repository_id=$4 AND x.actor_id=$5 AND x.branch=$6 AND x.expected_main_sha=$7 AND x.plan_fingerprint=$8 AND x.request_hash=$9 AND x.remote_id=$10 AND x.installation_id=$11 AND p.state='PROVISIONING' AND p.base_sha=$7 AND p.target_sha=$7 AND p.head_sha IS NULL AND o.kind='REVERT' AND o.state IN ('PENDING','RUNNING','UNKNOWN') AND o.expected_sha=$7 AND o.request_hash=$9 AND r.provider='GITHUB' AND r.default_branch='main' AND ltrim(r.remote_id,'0+')=$10 AND ltrim(r.installation_id,'0+')=$11 AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE' AND NOT EXISTS(SELECT 1 FROM git_operations other WHERE other.proposal_id=p.id AND other.id<>o.id AND other.state IN ('PENDING','RUNNING','UNKNOWN')) FOR SHARE OF x,p,r,m,u,o")
        .bind(lease.operation).bind(lease.organization).bind(lease.proposal).bind(lease.repository)
        .bind(lease.actor).bind(lease.branch.as_str()).bind(lease.expected_main.as_str())
        .bind(&lease.plan_fingerprint).bind(&lease.request_hash).bind(&lease.remote_id).bind(&lease.installation_id)
        .fetch_optional(connection).await?;
    if found == Some(lease.proposal) {
        Ok(())
    } else {
        Err(RestorationJournalError::AccessRevoked)
    }
}

async fn insert_write(
    connection: &mut PgConnection,
    lease: &RestorationLease,
    phase: &str,
    branch_sha: Option<&CommitSha>,
    commit_sha: Option<&CommitSha>,
) -> Result<(), RestorationJournalError> {
    sqlx::query("INSERT INTO restoration_writes(operation_id,phase,branch_sha,commit_sha,fence_worker,fence_attempt) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(lease.operation).bind(phase).bind(branch_sha.map(CommitSha::as_str))
        .bind(commit_sha.map(CommitSha::as_str)).bind(lease.worker).bind(lease.attempts)
        .execute(connection).await?;
    Ok(())
}

async fn audit(
    connection: &mut PgConnection,
    lease: &RestorationLease,
    action: &'static str,
    result: &'static str,
) -> Result<(), RestorationJournalError> {
    sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,$4,$5,$6,$6,$7,$8)")
        .bind(Uuid::new_v4()).bind(lease.organization).bind(lease.actor).bind(action)
        .bind(lease.proposal).bind(lease.expected_main.as_str()).bind(lease.operation).bind(result)
        .execute(connection).await?;
    Ok(())
}

fn inverse_title(number: i64, title: &str) -> String {
    let prefix = format!("Revert #{number}: ");
    let remaining = 120usize.saturating_sub(prefix.chars().count());
    format!(
        "{prefix}{}",
        title.chars().take(remaining).collect::<String>()
    )
}

fn request_hash(
    actor: Uuid,
    source: &RestorationSource,
    before: &CommitSha,
    main: &CommitSha,
    fingerprint: &str,
) -> String {
    format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                "specspace-restoration-request-v1",
                actor,
                source.repository_id,
                source.source_operation_id,
                &source.merge_commit_sha,
                before.as_str(),
                main.as_str(),
                fingerprint,
            ))
            .unwrap_or_default()
        )
    )
}

fn unavailable(_: sqlx::Error) -> RestorationError {
    RestorationError::Unavailable
}

fn reservation_error(error: sqlx::Error) -> RestorationError {
    if error.as_database_error().is_some_and(|error| {
        error.is_unique_violation()
            && error.constraint() == Some("proposals_repository_id_branch_key_key")
    }) {
        RestorationError::BranchTaken
    } else {
        RestorationError::Unavailable
    }
}
