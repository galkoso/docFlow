use super::*;
use async_trait::async_trait;
use specspace_application::{
    comparison_reader::{BoundProviderFactory, ComparisonReadError, RepositoryBinding},
    native_enforcement::{EnforcementProviderError, EnforcementProviderFactory},
    pr_sync::{PrMergeProviderFactory, PrProviderError, PrProviderFactory},
    review_check_publication::{CheckProviderError, RequiredCheckProviderFactory},
};
use specspace_git_adapter::pull_requests::PullRequestMergeProvider;
use specspace_infrastructure::merges::{
    MergeAdmissionProviders, MergeStoreError, MergeTarget, MergeWork, MergeWorker,
    MergeWorkerProviders, PgMerges,
};
use specspace_infrastructure::pr_lifecycle::{ProviderWorkflowDispatcher, ProviderWorkflowWork};
use specspace_infrastructure::restorations::PgRestorations;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

struct UnusedMergeProvider(AtomicUsize);
#[async_trait]
impl PrMergeProviderFactory for UnusedMergeProvider {
    async fn pr_merge_provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestMergeProvider>, PrProviderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("an uncertain merge must be reconciled without another Merge")
    }
}
struct UnusedAdmissionProviders;
#[async_trait]
impl PrProviderFactory for UnusedAdmissionProviders {
    async fn pr_provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<Arc<dyn specspace_git_adapter::pull_requests::PullRequestProvider>, PrProviderError>
    {
        panic!("reconciliation must not repeat admission")
    }
}
#[async_trait]
impl EnforcementProviderFactory for UnusedAdmissionProviders {
    async fn enforcement_provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<
        Arc<dyn specspace_git_adapter::enforcement::NativeEnforcementProvider>,
        EnforcementProviderError,
    > {
        panic!("reconciliation must not repeat admission")
    }
}
#[async_trait]
impl RequiredCheckProviderFactory for UnusedAdmissionProviders {
    async fn required_check_provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<Arc<dyn specspace_git_adapter::checks::RequiredCheckProvider>, CheckProviderError>
    {
        panic!("reconciliation must not repeat admission")
    }
}

struct UnusedGitProvider;
#[async_trait]
impl BoundProviderFactory for UnusedGitProvider {
    async fn provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<Arc<dyn specspace_git_adapter::GitProvider>, ComparisonReadError> {
        panic!("an active repository merge lock must reject admission before provider reads")
    }
}

async fn seed_uncertain_merge(pool: &PgPool, f: &Fixture) -> (Uuid, Uuid, Uuid) {
    let snapshot: Uuid =
        sqlx::query_scalar("SELECT active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(pool)
            .await
            .unwrap();
    let op = Uuid::new_v4();
    let job = Uuid::new_v4();
    let request_hash = "a".repeat(64);
    let request_id = Uuid::new_v4();
    let prior_worker = Uuid::new_v4();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha) SELECT $1,p.organization_id,p.id,$2,'MERGE',$3,$4,p.head_sha FROM proposals p WHERE p.id=$5")
        .bind(op).bind(f.owner).bind(request_id.to_string()).bind(&request_hash).bind(f.proposal)
        .execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO jobs(id,organization_id,operation_id,kind,payload,max_attempts) SELECT $1,organization_id,$2,'MERGE_PROPOSAL',jsonb_build_object('operation_id',$2),12 FROM proposals WHERE id=$3")
        .bind(job).bind(op).bind(f.proposal).execute(&mut *tx).await.unwrap();
    let audit = Uuid::new_v4();
    let event = Uuid::new_v4();
    sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) SELECT $1,organization_id,$2,'MERGE_RESERVED',$3,target_sha,$4,$5,'QUEUED' FROM proposals WHERE id=$3")
        .bind(audit).bind(f.owner).bind(f.proposal).bind(snapshot.to_string()).bind(op).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) SELECT $1,organization_id,'MERGE_RESERVED',$2,jsonb_build_object('operation_id',$3,'snapshot_id',$4,'job_id',$5) FROM proposals WHERE id=$2")
        .bind(event).bind(f.proposal).bind(op).bind(snapshot).bind(job).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO merge_intents(operation_id,job_id,organization_id,proposal_id,repository_id,actor_id,snapshot_id,pr_number,provider_id,branch,remote_id,installation_id,expected_head,expected_target,merge_base_sha,proposal_version,configuration_version,policy_version,fingerprint,evidence_digest,authority_digest,request_hash,audit_id,event_id) SELECT $1,$2,p.organization_id,p.id,p.repository_id,$3,s.id,9,'77',p.branch,r.remote_id,r.installation_id,p.head_sha,p.target_sha,s.merge_base_sha,p.version,p.review_configuration_version,g.policy_version,s.fingerprint,s.evidence_digest,$4,$5,$6,$7 FROM proposals p JOIN repositories r ON r.id=p.repository_id JOIN organizations g ON g.id=p.organization_id JOIN review_snapshots s ON s.id=p.active_review_snapshot_id WHERE p.id=$8")
        .bind(op).bind(job).bind(f.owner).bind("b".repeat(64)).bind(&request_hash).bind(audit).bind(event).bind(f.proposal)
        .execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO merge_repository_locks(repository_id,organization_id,operation_id) VALUES($1,$2,$3)")
        .bind(f.repository).bind(f.org).bind(op).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE proposals SET state='MERGING' WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // Record the provider write under a live fence, then model a lost response.
    sqlx::query("UPDATE jobs SET state='RUNNING',attempts=1,lease_owner=$2,leased_until=clock_timestamp()+interval '1 minute' WHERE id=$1")
        .bind(job).bind(prior_worker).execute(pool).await.unwrap();
    let mut started = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO merge_writes(operation_id,expected_head,fence_worker,fence_attempt) SELECT $1,expected_head,$2,1 FROM merge_intents WHERE operation_id=$1")
        .bind(op).bind(prior_worker).execute(&mut *started).await.unwrap();
    sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) SELECT $1,organization_id,actor_id,'MERGE_WRITE_STARTED',proposal_id,expected_head,operation_id,'STARTED' FROM merge_intents WHERE operation_id=$2")
        .bind(Uuid::new_v4()).bind(op).execute(&mut *started).await.unwrap();
    sqlx::query("UPDATE git_operations SET state='RUNNING' WHERE id=$1")
        .bind(op)
        .execute(&mut *started)
        .await
        .unwrap();
    started.commit().await.unwrap();
    sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(job)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE git_operations SET state='UNKNOWN' WHERE id=$1")
        .bind(op)
        .execute(pool)
        .await
        .unwrap();
    (op, job, snapshot)
}

#[sqlx::test(migrations = "../../migrations")]
async fn timed_out_provider_merge_is_reconciled_without_a_second_merge(pool: PgPool) {
    let (f, lifecycle, git, observer) = setup_observer(&pool, true).await;
    lifecycle.mode.store(13, Ordering::SeqCst); // fresh open, non-draft PR observation
    sqlx::query("UPDATE memberships SET role='MAINTAINER' WHERE organization_id=$1 AND user_id=$2")
        .bind(f.org)
        .bind(f.owner)
        .execute(&pool)
        .await
        .unwrap();
    let mut approval = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED' WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    approval.commit().await.unwrap();
    sqlx::query("UPDATE repositories SET current_main_sha=$2 WHERE id=$1")
        .bind(f.repository)
        .bind(sha(2).as_str())
        .execute(&pool)
        .await
        .unwrap();
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    lifecycle.mode.store(2, Ordering::SeqCst); // provider completed merge before response was lost
    let (operation, job, snapshot) = seed_uncertain_merge(&pool, &f).await;
    let merge = Arc::new(UnusedMergeProvider(AtomicUsize::new(0)));
    let unused = Arc::new(UnusedAdmissionProviders);
    let worker = MergeWorker::new(
        Arc::new(PgMerges::new(pool.clone())),
        MergeWorkerProviders {
            refs: Arc::new(GitFactory {
                repository: f.repository,
                git: git.clone(),
            }),
            prs: unused.clone(),
            merge: merge.clone(),
            enforcement: unused.clone(),
            checks: unused,
            lifecycle: Arc::new(LifecycleFactory {
                repository: f.repository,
                provider: lifecycle.clone(),
            }),
        },
        Duration::from_secs(30),
    )
    .unwrap();

    let reads_before_reconcile = lifecycle.reads.load(Ordering::SeqCst);
    let work = worker.run_once().await.unwrap();
    let job_result: serde_json::Value = sqlx::query_scalar("SELECT result FROM jobs WHERE id=$1")
        .bind(job)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        work,
        MergeWork::Completed(job, "MERGED".into()),
        "job result: {job_result}"
    );
    assert_eq!(merge.0.load(Ordering::SeqCst), 0);
    assert_eq!(
        lifecycle.reads.load(Ordering::SeqCst),
        reads_before_reconcile + 1
    );
    let (disposition, commit, main, op_state, job_state, proposal_state, active_snapshot): (String,String,String,String,String,String,Option<Uuid>) = sqlx::query_as("SELECT x.disposition,x.merge_commit_sha,x.observed_main_sha,o.state,j.state,p.state,p.active_review_snapshot_id FROM merge_results x JOIN git_operations o ON o.id=x.operation_id JOIN jobs j ON j.operation_id=o.id JOIN proposals p ON p.id=o.proposal_id WHERE x.operation_id=$1")
        .bind(operation).fetch_one(&pool).await.unwrap();
    assert_eq!(
        (disposition.as_str(), commit.as_str(), main.as_str()),
        ("MERGED", sha(2).as_str(), sha(2).as_str())
    );
    assert_eq!(
        (
            op_state.as_str(),
            job_state.as_str(),
            proposal_state.as_str()
        ),
        ("SUCCEEDED", "SUCCEEDED", "MERGED")
    );
    assert_eq!(active_snapshot, None);
    assert_eq!(
        PgMerges::new(pool.clone())
            .history(f.owner, f.repository)
            .await
            .unwrap()
            .first()
            .map(|entry| entry.merge_commit_sha.as_str()),
        Some(sha(2).as_str())
    );
    let indexed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM search_index_snapshots s JOIN jobs j ON j.id=s.job_id WHERE s.repository_id=$1 AND s.snapshot_sha=$2 AND j.kind='INDEX_SNAPSHOT' AND j.state='QUEUED')")
        .bind(f.repository).bind(sha(2).as_str()).fetch_one(&pool).await.unwrap();
    assert!(indexed);
    let cleared: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM merge_repository_locks WHERE operation_id=$1) AND EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=$1) AND EXISTS(SELECT 1 FROM merge_intents WHERE operation_id=$1 AND snapshot_id=$2)")
        .bind(operation).bind(snapshot).fetch_one(&pool).await.unwrap();
    assert!(cleared);
}

#[sqlx::test(migrations = "../../migrations")]
async fn uncertain_restoration_commit_recovery_requeues_and_replays_same_journal(pool: PgPool) {
    let (f, lifecycle, git, observer) = setup_observer(&pool, true).await;
    lifecycle.mode.store(13, Ordering::SeqCst);
    sqlx::query("UPDATE memberships SET role='MAINTAINER' WHERE organization_id=$1 AND user_id=$2")
        .bind(f.org)
        .bind(f.owner)
        .execute(&pool)
        .await
        .unwrap();
    let mut approval = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED' WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    approval.commit().await.unwrap();
    sqlx::query("UPDATE repositories SET current_main_sha=$2 WHERE id=$1")
        .bind(f.repository)
        .bind(sha(2).as_str())
        .execute(&pool)
        .await
        .unwrap();
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    lifecycle.mode.store(2, Ordering::SeqCst);
    let (merge_operation, merge_job, _) = seed_uncertain_merge(&pool, &f).await;
    let unused = Arc::new(UnusedAdmissionProviders);
    let merge_worker = MergeWorker::new(
        Arc::new(PgMerges::new(pool.clone())),
        MergeWorkerProviders {
            refs: Arc::new(GitFactory {
                repository: f.repository,
                git,
            }),
            prs: unused.clone(),
            merge: Arc::new(UnusedMergeProvider(AtomicUsize::new(0))),
            enforcement: unused.clone(),
            checks: unused,
            lifecycle: Arc::new(LifecycleFactory {
                repository: f.repository,
                provider: lifecycle,
            }),
        },
        Duration::from_secs(30),
    )
    .unwrap();
    assert_eq!(
        merge_worker.run_once().await.unwrap(),
        MergeWork::Completed(merge_job, "MERGED".into())
    );
    let source = PgMerges::new(pool.clone())
        .restoration_source(f.owner, f.repository, sha(2).as_str())
        .await
        .unwrap()
        .unwrap();
    let before = CommitSha::parse(source.merge_parent_sha.clone()).unwrap();
    let observed_main = CommitSha::parse(source.observed_main_sha.clone()).unwrap();
    let restorations = PgRestorations::new(pool.clone());
    let ticket = restorations
        .reserve(
            f.owner,
            &source,
            &before,
            &observed_main,
            &"d".repeat(64),
            &IdempotencyKey::parse("restore-unknown-commit").unwrap(),
        )
        .await
        .unwrap();
    let worker = Uuid::new_v4();
    let lease = restorations.claim(worker, 60).await.unwrap().unwrap();
    assert_eq!(lease.operation(), ticket.operation_id);
    restorations.begin_branch(&lease).await.unwrap();
    restorations.branch_ready(&lease).await.unwrap();
    restorations.begin_commit(&lease).await.unwrap();
    assert!(
        !restorations
            .fail(&lease, "PROVIDER_RESPONSE_LOST", None, true)
            .await
            .unwrap()
    );

    let admin = user(&pool, f.org, "ADMIN", vec![]).await;
    let request_id = Uuid::new_v4();
    let first = restorations
        .recover_unknown(admin, ticket.proposal_id, request_id)
        .await
        .unwrap();
    assert!(!first.replayed);
    let replay = restorations
        .recover_unknown(admin, ticket.proposal_id, request_id)
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.proposal_id, ticket.proposal_id);

    let (job_state, attempts, max_attempts, operation_state, write_count, recovery_count): (
        String,
        i32,
        i32,
        String,
        i64,
        i64,
    ) = sqlx::query_as("SELECT j.state,j.attempts,j.max_attempts,o.state,(SELECT count(*) FROM restoration_writes w WHERE w.operation_id=o.id AND w.phase='COMMIT_STARTED'),(SELECT count(*) FROM restoration_recoveries r WHERE r.operation_id=o.id) FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE o.id=$1")
        .bind(ticket.operation_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (
            job_state.as_str(),
            attempts,
            max_attempts,
            operation_state.as_str()
        ),
        ("QUEUED", 1, 13, "UNKNOWN")
    );
    assert_eq!((write_count, recovery_count), (1, 1));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_events WHERE operation_id=$1 AND action='PROPOSAL_RESTORATION_RECOVERY_QUEUED' AND actor_id=$2 AND after_ref=$3 AND result='OBSERVE_STARTED'")
            .bind(ticket.operation_id)
            .bind(admin)
            .bind(request_id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );

    let observer_worker = Uuid::new_v4();
    let observer_lease = restorations
        .claim(observer_worker, 60)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observer_lease.phase(), Some("COMMIT_STARTED"));
    restorations.begin_commit(&observer_lease).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM restoration_writes WHERE operation_id=$1 AND phase='COMMIT_STARTED'")
            .bind(ticket.operation_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        1,
        "a recovered COMMIT_STARTED operation remains observation-only"
    );
    let op_state: String = sqlx::query_scalar("SELECT state FROM git_operations WHERE id=$1")
        .bind(merge_operation)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(op_state, "SUCCEEDED");
}

#[sqlx::test(migrations = "../../migrations")]
async fn repository_lock_rejects_duplicate_acquisition_without_losing_first_merge(pool: PgPool) {
    let (f, lifecycle, _, observer) = setup_observer(&pool, true).await;
    lifecycle.mode.store(13, Ordering::SeqCst);
    sqlx::query("UPDATE memberships SET role='MAINTAINER' WHERE organization_id=$1 AND user_id=$2")
        .bind(f.org)
        .bind(f.owner)
        .execute(&pool)
        .await
        .unwrap();
    let mut approval = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED' WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    approval.commit().await.unwrap();
    sqlx::query("UPDATE repositories SET current_main_sha=$2 WHERE id=$1")
        .bind(f.repository)
        .bind(sha(2).as_str())
        .execute(&pool)
        .await
        .unwrap();
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    let (operation, _, _) = seed_uncertain_merge(&pool, &f).await;
    let competing_proposal = Uuid::new_v4();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) SELECT $2,organization_id,repository_id,'Competing merge','change/competing-merge',owner_id,author_id,team_id,'DRAFT','A second proposal in the same repository','UNDECIDED',base_sha,head_sha,target_sha FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .bind(competing_proposal)
        .execute(&pool)
        .await
        .unwrap();
    let competing = PgMerges::new(pool.clone())
        .reserve(
            MergeTarget {
                actor: f.owner,
                proposal: competing_proposal,
                snapshot: Uuid::new_v4(),
            },
            specspace_application::merge_admission::MergeRequest {
                request_id: Uuid::new_v4(),
                expected_fingerprint: "a".repeat(64),
            },
            MergeAdmissionProviders {
                refs: Arc::new(UnusedGitProvider),
                prs: Arc::new(UnusedAdmissionProviders),
                enforcement: Arc::new(UnusedAdmissionProviders),
                checks: Arc::new(UnusedAdmissionProviders),
            },
        )
        .await;
    assert!(matches!(competing, Err(MergeStoreError::Busy)));
    let admitted_merges: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='MERGE'), \
         (SELECT count(*) FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE o.proposal_id=$1 AND j.kind='MERGE_PROPOSAL'), \
         (SELECT count(*) FROM merge_intents WHERE repository_id=$2), \
         (SELECT count(*) FROM git_operations WHERE proposal_id=$3 AND kind='MERGE')",
    )
    .bind(f.proposal)
    .bind(f.repository)
    .bind(competing_proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(admitted_merges, (1, 1, 1, 0));

    let mut tx = pool.begin().await.unwrap();
    let conflict = sqlx::query("INSERT INTO merge_repository_locks(repository_id,organization_id,operation_id) VALUES($1,$2,$3)")
        .bind(f.repository)
        .bind(f.org)
        .bind(operation)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        conflict
            .as_database_error()
            .and_then(|error| error.constraint()),
        Some("merge_repository_locks_pkey")
    );
    assert_eq!(MergeStoreError::from(conflict), MergeStoreError::Busy);
    tx.rollback().await.unwrap();

    let first_still_owns_lock: bool = sqlx::query_scalar("SELECT p.state='MERGING' AND o.state='UNKNOWN' AND l.operation_id=$2 FROM proposals p JOIN git_operations o ON o.proposal_id=p.id JOIN merge_repository_locks l ON l.repository_id=p.repository_id WHERE p.id=$1 AND o.id=$2")
        .bind(f.proposal)
        .bind(operation)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(first_still_owns_lock);
}

async fn frame(pool: &PgPool, p: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT provider_workflow_frame(p) FROM proposals p WHERE id=$1")
        .bind(p)
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn apply(pool: &PgPool, p: Uuid) -> Uuid {
    match ProviderWorkflowDispatcher::new(pool.clone())
        .run_once()
        .await
        .unwrap()
    {
        ProviderWorkflowWork::Applied {
            proposal,
            transition,
        } => {
            assert_eq!(proposal, p);
            transition
        }
        result => panic!("expected workflow transition, got {result:?}"),
    }
}
async fn idle(pool: &PgPool) {
    assert_eq!(
        ProviderWorkflowDispatcher::new(pool.clone())
            .run_once()
            .await
            .unwrap(),
        ProviderWorkflowWork::Idle
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_candidate_rechecks_after_another_dispatcher_commits(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    // Pause only the contender after reading its statement snapshot, before
    // SELECT FOR UPDATE can lock the proposal. The winner then commits first.
    sqlx::raw_sql("ALTER FUNCTION provider_workflow_source(uuid,uuid) RENAME TO provider_workflow_source_unpaused;
      CREATE FUNCTION provider_workflow_source(o uuid,pid uuid) RETURNS uuid LANGUAGE plpgsql STABLE AS $$
      DECLARE result uuid; BEGIN result:=provider_workflow_source_unpaused(o,pid);
      IF result IS NOT NULL AND current_setting('application_name')='workflow-contender' THEN PERFORM pg_advisory_xact_lock(430043); END IF;
      RETURN result; END $$;")
        .execute(&pool).await.unwrap();
    let contender_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(
            pool.connect_options()
                .as_ref()
                .clone()
                .application_name("workflow-contender"),
        )
        .await
        .unwrap();
    let mut barrier = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(430043)")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let contender = tokio::spawn({
        let pool = contender_pool.clone();
        async move { ProviderWorkflowDispatcher::new(pool).run_once().await }
    });
    tokio::time::timeout(Duration::from_secs(3),async {
        loop {
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND application_name='workflow-contender' AND wait_event_type='Lock')").fetch_one(&pool).await.unwrap();
            if waiting {break;}
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    apply(&pool, f.proposal).await;
    barrier.commit().await.unwrap();
    assert_eq!(contender.await.unwrap(), Ok(ProviderWorkflowWork::Idle));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM provider_workflow_transitions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    contender_pool.close().await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn newer_manual_and_signed_hints_require_resampling_before_workflow_application(
    pool: PgPool,
) {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use specspace_git_adapter::webhooks::GitHubWebhookVerifier;
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    let before = frame(&pool, f.proposal).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    specspace_infrastructure::ref_refresh::PgRefRefresh::new(pool.clone())
        .request(
            f.owner,
            f.proposal,
            &IdempotencyKey::parse("workflow-followup").unwrap(),
        )
        .await
        .unwrap();
    idle(&pool).await; // a newer request makes the recorded close insufficient
    provider.mode.store(0, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    idle(&pool).await;
    assert_eq!(frame(&pool, f.proposal).await, before);

    provider.mode.store(1, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    let secret = b"synthetic workflow wake";
    let body = br#"{"repository":{"id":42},"installation":{"id":7}}"#;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(body);
    let hint = GitHubWebhookVerifier::new(secret)
        .unwrap()
        .verify(
            &Uuid::new_v4().to_string(),
            "pull_request",
            &format!("sha256={:x}", mac.finalize().into_bytes()),
            body,
        )
        .unwrap();
    specspace_infrastructure::github_webhooks::PgGitHubWebhooks::new(pool.clone())
        .accept(&hint)
        .await
        .unwrap();
    idle(&pool).await; // signed wakes carry no state authority; read again first
    provider.mode.store(0, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    idle(&pool).await;
    assert_eq!(frame(&pool, f.proposal).await, before);
}

#[sqlx::test(migrations = "../../migrations")]
async fn external_close_has_system_provenance_and_recovery_never_reopens(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    let before = frame(&pool, f.proposal).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    let transition = apply(&pool, f.proposal).await;
    let after = frame(&pool, f.proposal).await;
    assert_eq!(after["state"], "CLOSED");
    assert_eq!(after["blocked"], true);
    assert_eq!(after["snapshot"], serde_json::Value::Null);
    assert_eq!(
        after["version"].as_i64(),
        Some(before["version"].as_i64().unwrap() + 1)
    );
    for key in ["head_sha", "target_sha", "base_sha", "delivery_status"] {
        assert_eq!(after[key], before[key]);
    }
    let provenance:bool=sqlx::query_scalar("SELECT a.actor_id IS NULL AND a.operation_id IS NULL AND a.result='CLOSED' AND e.payload->>'origin'='GITHUB_EXTERNAL' AND e.payload->>'transition_id'=t.id::text FROM provider_workflow_transitions t JOIN audit_events a ON a.id=t.audit_id JOIN outbox e ON e.id=t.event_id WHERE t.id=$1")
        .bind(transition).fetch_one(&pool).await.unwrap();
    assert!(provenance);
    idle(&pool).await;
    observer.run_once().await.unwrap(); // fresh terminal scope, same closed fact
    idle(&pool).await;
    provider.mode.store(0, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    let recovered = frame(&pool, f.proposal).await;
    assert_eq!(recovered["state"], "CLOSED");
    assert_eq!(recovered["blocked"], false);
    assert_eq!(recovered["snapshot"], serde_json::Value::Null);
    observer.run_once().await.unwrap();
    idle(&pool).await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn only_main_verified_merge_changes_workflow_and_never_delivery(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    let before = frame(&pool, f.proposal).await;
    provider.mode.store(3, Ordering::SeqCst); // merge commit not reachable from main
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    assert_eq!(frame(&pool, f.proposal).await["state"], before["state"]);
    provider.mode.store(2, Ordering::SeqCst); // verified squash merge, head != merge commit
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    let after = frame(&pool, f.proposal).await;
    assert_eq!(after["state"], "MERGED");
    assert_eq!(after["target_sha"], sha(2).as_str());
    assert_eq!(after["base_sha"], before["base_sha"]);
    assert_eq!(after["delivery_status"], "PLANNED");
    assert_eq!(after["snapshot"], serde_json::Value::Null);
    provider.mode.store(0, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    idle(&pool).await;
    assert_eq!(frame(&pool, f.proposal).await, after);
}

#[sqlx::test(migrations = "../../migrations")]
async fn missing_pr_blocks_new_review_across_edits_and_recovery_does_not_revive_snapshot(
    pool: PgPool,
) {
    let (f, provider, git, observer) = setup_observer(&pool, true).await;
    let original = frame(&pool, f.proposal).await;
    assert!(!original["snapshot"].is_null());
    provider.mode.store(4, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    let blocked = frame(&pool, f.proposal).await;
    assert_eq!(blocked["state"], "IN_REVIEW");
    assert_eq!(blocked["blocked"], true);
    for _ in 0..2 {
        assert!(matches!(
            PgReviewAuthorization::new(pool.clone())
                .resolve(f.owner, f.proposal, &expectation())
                .await,
            Err(ReviewContextError::StateChanged)
        ));
        sqlx::query("UPDATE proposals SET version=version+1 WHERE id=$1")
            .bind(f.proposal)
            .execute(&pool)
            .await
            .unwrap();
    }
    observer.run_once().await.unwrap();
    idle(&pool).await; // repeated negative facts cannot churn the version
    provider.mode.store(0, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    let recovered = frame(&pool, f.proposal).await;
    assert_eq!(recovered["state"], "IN_REVIEW");
    assert_eq!(recovered["blocked"], false);
    assert_eq!(recovered["snapshot"], serde_json::Value::Null);
    let mut expected = expectation();
    expected.proposal_version = recovered["version"].as_i64().unwrap();
    assert!(
        PgReviewAuthorization::new(pool.clone())
            .resolve(f.owner, f.proposal, &expected)
            .await
            .is_ok()
    );
    // Historical review remains; it was never rewritten into approval of recovery.
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM review_snapshots WHERE id=$1)")
            .bind(Uuid::parse_str(original["snapshot"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(exists);
    let factory = Arc::new(Factory {
        source: git.source.clone(),
        repository: f.repository,
    });
    let reader = Arc::new(
        ComparisonReader::new(
            Arc::new(PgComparisonAuthorization::new(pool.clone())),
            factory.clone(),
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let preparer = ReviewPreparer::new(
        Arc::new(PgReviewAuthorization::new(pool.clone())),
        reader,
        factory,
        Duration::from_secs(30),
    )
    .unwrap();
    let (lease, verified) = prepared(&pool, &f, &preparer, expected.proposal_version).await;
    let fresh = PgReviewSnapshots::new(pool.clone())
        .publish(&lease, &verified, &preparer)
        .await
        .unwrap();
    assert!(fresh.activated);
    assert_ne!(
        fresh.snapshot_id.to_string(),
        original["snapshot"].as_str().unwrap()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn negative_fact_demotes_approved_and_verified_merge_can_follow_external_close(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    let mut approval = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED',version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    approval.commit().await.unwrap();
    provider.mode.store(4, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    assert_eq!(frame(&pool, f.proposal).await["state"], "IN_REVIEW");
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    assert_eq!(frame(&pool, f.proposal).await["state"], "CLOSED");
    provider.mode.store(2, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    apply(&pool, f.proposal).await;
    assert_eq!(frame(&pool, f.proposal).await["state"], "MERGED");
}

#[sqlx::test(migrations = "../../migrations")]
async fn unresolved_merge_journal_is_preserved_by_provider_workflow(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(13, Ordering::SeqCst);
    sqlx::query("UPDATE memberships SET role='MAINTAINER' WHERE organization_id=$1 AND user_id=$2")
        .bind(f.org)
        .bind(f.owner)
        .execute(&pool)
        .await
        .unwrap();
    let mut approval = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED' WHERE id=$1")
        .bind(f.proposal)
        .execute(&mut *approval)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&mut *approval)
        .await
        .unwrap();
    approval.commit().await.unwrap();
    sqlx::query("UPDATE repositories SET current_main_sha=$2 WHERE id=$1")
        .bind(f.repository)
        .bind(sha(2).as_str())
        .execute(&pool)
        .await
        .unwrap();
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    let (operation, _, _) = seed_uncertain_merge(&pool, &f).await;
    let before = frame(&pool, f.proposal).await;
    provider.mode.store(2, Ordering::SeqCst);
    assert!(matches!(
        observer.run_once().await.unwrap(),
        W::Observed(proposal, Some(_)) if proposal == f.proposal
    ));
    idle(&pool).await;
    assert_eq!(frame(&pool, f.proposal).await, before);
    let journaled: bool = sqlx::query_scalar("SELECT o.state='UNKNOWN' AND p.state='MERGING' AND EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id) AND EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=o.id) FROM git_operations o JOIN proposals p ON p.id=o.proposal_id WHERE o.id=$1")
        .bind(operation)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(journaled);
}

#[sqlx::test(migrations = "../../migrations")]
async fn stale_replaced_and_rebound_observations_cannot_apply(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    sqlx::query("UPDATE proposal_pr_poll SET checked_at=clock_timestamp()-interval '91 seconds' WHERE proposal_id=$1").bind(f.proposal).execute(&pool).await.unwrap();
    idle(&pool).await;
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    sqlx::query("UPDATE proposals SET version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    idle(&pool).await;
    observer.run_once().await.unwrap();
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=$1")
        .bind(f.repository)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=$1")
        .bind(f.repository)
        .execute(&pool)
        .await
        .unwrap();
    idle(&pool).await;
    observer.run_once().await.unwrap();
    provider.mode.store(0, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    observer.run_once().await.unwrap();
    idle(&pool).await; // newer OPEN supplants CLOSED, no historic event replay
    assert_eq!(frame(&pool, f.proposal).await["state"], "IN_REVIEW");
}

#[sqlx::test(migrations = "../../migrations")]
async fn failure_rolls_back_and_concurrent_dispatchers_publish_one_immutable_transition(
    pool: PgPool,
) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    let before = frame(&pool, f.proposal).await;
    sqlx::raw_sql("CREATE FUNCTION deny_provider_workflow() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='PROVIDER_WORKFLOW_APPLIED' THEN RAISE EXCEPTION 'synthetic failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER deny_provider_workflow BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION deny_provider_workflow();").execute(&pool).await.unwrap();
    assert_eq!(
        ProviderWorkflowDispatcher::new(pool.clone())
            .run_once()
            .await,
        Err(PrLifecycleError::Unavailable)
    );
    assert_eq!(frame(&pool, f.proposal).await, before);
    sqlx::query("DROP TRIGGER deny_provider_workflow ON audit_events")
        .execute(&pool)
        .await
        .unwrap();
    let a = ProviderWorkflowDispatcher::new(pool.clone());
    let b = ProviderWorkflowDispatcher::new(pool.clone());
    let (a, b) = tokio::join!(a.run_once(), b.run_once());
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(
        results
            .iter()
            .filter(|w| matches!(w, ProviderWorkflowWork::Applied { .. }))
            .count(),
        1
    );
    for query in [
        "UPDATE provider_workflow_transitions SET kind='MERGED'",
        "DELETE FROM provider_workflow_transitions",
        "TRUNCATE provider_workflow_transitions",
        "UPDATE proposals SET provider_review_blocked=false",
        "UPDATE proposals SET last_provider_transition_id=NULL",
        "UPDATE outbox SET payload='{}' WHERE event_type='PROVIDER_WORKFLOW_APPLIED'",
        "DELETE FROM outbox WHERE event_type='PROVIDER_WORKFLOW_APPLIED'",
    ] {
        assert!(sqlx::query(query).execute(&pool).await.is_err(), "{query}");
    }
    sqlx::query(
        "UPDATE outbox SET sent_at=clock_timestamp() WHERE event_type='PROVIDER_WORKFLOW_APPLIED'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        sqlx::query("UPDATE outbox SET sent_at=NULL WHERE event_type='PROVIDER_WORKFLOW_APPLIED'")
            .execute(&pool)
            .await
            .is_err()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn transition_without_exact_proposal_audit_and_event_cannot_commit(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(1, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    let before = frame(&pool, f.proposal).await;
    for update_proposal in [false, true] {
        let mut tx = pool.begin().await.unwrap();
        let id = Uuid::new_v4();
        let (audit, event): (Uuid, Uuid) =
            sqlx::query_as("SELECT a.id,e.id FROM audit_events a CROSS JOIN outbox e LIMIT 1")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        sqlx::query("INSERT INTO provider_workflow_transitions(id,organization_id,proposal_id,repository_id,observation_id,audit_id,event_id) SELECT $1,$2,$3,$4,last_observation,$5,$6 FROM proposal_pr_poll WHERE proposal_id=$3")
            .bind(id).bind(f.org).bind(f.proposal).bind(f.repository).bind(audit).bind(event).execute(&mut *tx).await.unwrap();
        if update_proposal {
            sqlx::query("UPDATE proposals SET state='CLOSED',version=version+1,active_review_snapshot_id=NULL,provider_review_blocked=true,last_provider_transition_id=$2 WHERE id=$1").bind(f.proposal).bind(id).execute(&mut *tx).await.unwrap();
        }
        assert!(tx.commit().await.is_err());
        assert_eq!(frame(&pool, f.proposal).await, before);
    }
    apply(&pool, f.proposal).await;
}
