use super::*;
use specspace_application::comparison_reader::{
    BoundProviderFactory, ComparisonReadError, RepositoryBinding,
};
use specspace_infrastructure::{
    ref_sync::{ProposalRefSynchronizer, RefSyncWork as W},
    review_checks::{CheckRevocationWork, ReviewCheckRevocationDispatcher},
};
use std::collections::VecDeque;
#[path = "ref_sync/refresh.rs"]
mod refresh;
#[path = "ref_sync/webhooks.rs"]
mod webhooks;

struct Refs {
    head: Mutex<VecDeque<Result<CommitSha, GitError>>>,
    target: Mutex<VecDeque<Result<CommitSha, GitError>>>,
    blocked: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    reads: AtomicUsize,
}
impl Refs {
    fn new(head: Result<CommitSha, GitError>, target: Result<CommitSha, GitError>) -> Arc<Self> {
        Arc::new(Self {
            head: Mutex::new(VecDeque::from([head])),
            target: Mutex::new(VecDeque::from([target])),
            blocked: AtomicBool::new(false),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
            reads: AtomicUsize::new(0),
        })
    }
    fn next(values: &Mutex<VecDeque<Result<CommitSha, GitError>>>) -> Result<CommitSha, GitError> {
        let mut values = values.lock().unwrap();
        if values.len() > 1 {
            values.pop_front().unwrap()
        } else {
            values.front().unwrap().clone()
        }
    }
}
#[async_trait]
impl GitProvider for Refs {
    async fn main_head(&self) -> Result<CommitSha, GitError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        if self.blocked.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        Self::next(&self.target)
    }
    async fn branch_head(
        &self,
        branch: &specspace_domain::BranchName,
    ) -> Result<CommitSha, GitError> {
        assert_eq!(branch.as_str(), "change/review-scope");
        Self::next(&self.head)
    }
    async fn create_branch(
        &self,
        _: &specspace_domain::BranchName,
        _: &CommitSha,
    ) -> Result<CommitSha, GitError> {
        panic!("ref observer cannot create refs")
    }
    async fn commit(
        &self,
        _: specspace_git_adapter::CommitRequest<'_>,
    ) -> Result<CommitSha, GitError> {
        panic!("ref observer cannot commit")
    }
    async fn read_text(
        &self,
        _: &CommitSha,
        _: &specspace_domain::RepositoryPath,
    ) -> Result<String, GitError> {
        panic!("ref observer cannot read content")
    }
    async fn read_bytes(
        &self,
        _: &CommitSha,
        _: &specspace_domain::RepositoryPath,
        _: usize,
    ) -> Result<Vec<u8>, GitError> {
        panic!("ref observer cannot read content")
    }
    async fn list_files(
        &self,
        _: &CommitSha,
    ) -> Result<Vec<specspace_git_adapter::FileEntry>, GitError> {
        panic!("ref observer cannot read trees")
    }
    async fn commit_metadata(
        &self,
        _: &CommitSha,
    ) -> Result<specspace_git_adapter::CommitMetadata, GitError> {
        panic!("ref observer cannot read commits")
    }
    async fn commit_receipt(
        &self,
        _: &CommitSha,
    ) -> Result<specspace_git_adapter::CommitReceipt, GitError> {
        panic!("ref observer cannot read receipts")
    }
    async fn merge_into_branch(
        &self,
        _: Uuid,
        _: Uuid,
        _: &BranchName,
        _: &CommitSha,
        _: &CommitSha,
    ) -> Result<specspace_git_adapter::MergeIntoBranchResult, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn merge_base(&self, _: &CommitSha, _: &CommitSha) -> Result<CommitSha, GitError> {
        panic!("ref observer cannot merge")
    }
    async fn is_ancestor(&self, _: &CommitSha, _: &CommitSha) -> Result<bool, GitError> {
        panic!("ref observer cannot inspect ancestry")
    }
}
struct Factory {
    repository: Uuid,
    refs: Arc<Refs>,
}
#[async_trait]
impl BoundProviderFactory for Factory {
    async fn provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn GitProvider>, ComparisonReadError> {
        assert_eq!(binding.repository, self.repository);
        assert_eq!(binding.remote_id, 42);
        assert_eq!(binding.installation_id, 7);
        Ok(self.refs.clone())
    }
}
async fn observer(pool: &PgPool, proposal: Uuid, refs: Arc<Refs>) -> ProposalRefSynchronizer {
    let repository = sqlx::query_scalar("SELECT repository_id FROM proposals WHERE id=$1")
        .bind(proposal)
        .fetch_one(pool)
        .await
        .unwrap();
    ProposalRefSynchronizer::new(pool.clone(), Arc::new(Factory { repository, refs }))
}
async fn published(pool: &PgPool) -> (Arc<PgReviewChecks>, Arc<Provider>, ReviewCheckWorker, Uuid) {
    let (store, provider, worker, job, proposal) = setup_worker(pool, true, 0).await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    (store, provider, worker, proposal)
}
async fn state(pool: &PgPool, proposal: Uuid) -> (String, String, i64, Option<Uuid>, String) {
    sqlx::query_as("SELECT head_sha,target_sha,version,active_review_snapshot_id,state FROM proposals WHERE id=$1").bind(proposal).fetch_one(pool).await.unwrap()
}
async fn due(pool: &PgPool, proposal: Uuid) {
    sqlx::query("UPDATE proposal_ref_poll SET next_at=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(proposal).execute(pool).await.unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn external_head_and_main_update_invalidates_reviews_and_dispatches_exact_old_check_failure(
    pool: PgPool,
) {
    let (store, provider, worker, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let after = state(&pool, proposal).await;
    assert_eq!(
        (&after.0, &after.1, after.2, after.3),
        (&"3".repeat(40), &"4".repeat(40), before.2 + 1, None)
    );
    assert_eq!(refs.reads.load(Ordering::SeqCst), 2);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    let revoker = ReviewCheckRevocationDispatcher::new(store);
    let job = match revoker.run_once().await.unwrap() {
        CheckRevocationWork::Enqueued { target, job, .. } => {
            assert_eq!(target, provider.operation);
            job
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
    due(&pool, proposal).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(state(&pool, proposal).await, after);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn unchanged_observations_preserve_the_current_snapshot_votes_and_version(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let sync = observer(&pool, proposal, Refs::new(Ok(sha(1)), Ok(sha(2)))).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT ref_state FROM proposal_ref_poll WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "SYNCED"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn missing_refs_keep_last_known_shas_but_invalidate_once_and_restoration_cannot_revive_old_review(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Err(GitError::BranchMissing), Err(GitError::BranchMissing));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let missing = state(&pool, proposal).await;
    assert_eq!(
        (&missing.0, &missing.1, missing.2, missing.3),
        (&before.0, &before.1, before.2 + 1, None)
    );
    due(&pool, proposal).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(state(&pool, proposal).await, missing);
    *refs.head.lock().unwrap() = VecDeque::from([Ok(sha(1))]);
    *refs.target.lock().unwrap() = VecDeque::from([Ok(sha(2))]);
    due(&pool, proposal).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let restored = state(&pool, proposal).await;
    assert_eq!((restored.2, restored.3), (before.2 + 2, None));
    assert_eq!(count(&pool, "proposal_ref_observations").await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn moving_samples_invalidate_without_publishing_a_mixed_or_partial_pair(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(3)));
    refs.target.lock().unwrap().push_back(Ok(sha(4)));
    let sync = observer(&pool, proposal, refs).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let moving = state(&pool, proposal).await;
    assert_eq!(
        (&moving.0, &moving.1, moving.2, moving.3),
        (&before.0, &before.1, before.2 + 1, None)
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT ref_state FROM proposal_ref_poll WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "MOVING"
    );
    due(&pool, proposal).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(state(&pool, proposal).await.1, "4".repeat(40));
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_errors_and_throttles_do_not_publish_partial_refs_and_backoff_is_shared(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(
        Ok(sha(1)),
        Err(GitError::RateLimited {
            retry_after_seconds: Some(172800),
        }),
    );
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Deferred(proposal));
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
    due(&pool, proposal).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason FROM proposal_ref_poll WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "RATE_LIMITED"
    );
    assert_eq!(count(&pool, "official_review_backoff").await, 1);
    assert!(sqlx::query_scalar::<_,bool>("SELECT bool_and(until_at>clock_timestamp()+interval '47 hours') FROM official_review_backoff").fetch_one(&pool).await.unwrap());
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_edits_and_connection_revoke_restore_discard_the_inflight_observation(
    pool: PgPool,
) {
    for connection in [false, true] {
        let (_, _, _, proposal) = published(&pool).await;
        if connection {
            // With no active snapshot, the existing binding invalidation trigger
            // does not advance the proposal version. The connection epoch must
            // still reject an edit-and-restore during provider IO.
            sqlx::query(
                "UPDATE proposals SET active_review_snapshot_id=NULL,version=version+1 WHERE id=$1",
            )
            .bind(proposal)
            .execute(&pool)
            .await
            .unwrap();
        }
        let before = state(&pool, proposal).await;
        let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
        refs.blocked.store(true, Ordering::SeqCst);
        let sync = observer(&pool, proposal, refs.clone()).await;
        let task = tokio::spawn(async move { sync.run_once().await });
        refs.started.notified().await;
        if connection {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(proposal).execute(&mut *tx).await.unwrap();
            sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(proposal).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        } else {
            sqlx::query("UPDATE proposals SET description='Concurrent source metadata edit',version=version+1 WHERE id=$1").bind(proposal).execute(&pool).await.unwrap();
        }
        let concurrent = state(&pool, proposal).await;
        refs.blocked.store(false, Ordering::SeqCst);
        refs.release.notify_waiters();
        assert_eq!(task.await.unwrap().unwrap(), W::Superseded(proposal));
        let after = state(&pool, proposal).await;
        assert_eq!((&after.0, &after.1), (&before.0, &before.1));
        assert_eq!(after, concurrent);
        assert_eq!(after.2, before.2 + i64::from(!connection));
        assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
        // Keep the next fixture's polling isolated from this deferred proposal.
        sqlx::query("UPDATE proposals SET state='CLOSED' WHERE id=$1")
            .bind(proposal)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn expired_old_reads_cannot_overwrite_a_new_workers_observation(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let old = Refs::new(Ok(sha(4)), Ok(sha(4)));
    old.blocked.store(true, Ordering::SeqCst);
    let sync = observer(&pool, proposal, old.clone()).await;
    let task = tokio::spawn(async move { sync.run_once().await });
    old.started.notified().await;
    sqlx::query("UPDATE proposal_ref_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(proposal).execute(&pool).await.unwrap();
    let next = observer(&pool, proposal, Refs::new(Ok(sha(3)), Ok(sha(3)))).await;
    assert!(matches!(next.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    old.blocked.store(false, Ordering::SeqCst);
    old.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::LeaseLost(proposal));
    assert_eq!(state(&pool, proposal).await.0, "3".repeat(40));
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn audit_failure_rolls_back_refs_snapshot_and_observation_then_expiry_allows_safe_retry(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    let sync = observer(&pool, proposal, refs).await;
    sqlx::raw_sql("CREATE FUNCTION reject_ref_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='PROPOSAL_REFS_SYNCHRONIZED' THEN RAISE EXCEPTION 'synthetic audit failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_ref_audit BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION reject_ref_audit();").execute(&pool).await.unwrap();
    assert!(sync.run_once().await.is_err());
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
    sqlx::raw_sql("DROP TRIGGER reject_ref_audit ON audit_events; UPDATE proposal_ref_poll SET leased_until=clock_timestamp()-interval '1 second'").execute(&pool).await.unwrap();
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
    assert!(
        sqlx::query("UPDATE proposal_ref_observations SET new_head=old_head")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM proposal_ref_observations")
            .execute(&pool)
            .await
            .is_err()
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_live_observation_cannot_borrow_an_unrelated_audit_and_event_to_change_refs(
    pool: PgPool,
) {
    let (_, provider, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    refs.blocked.store(true, Ordering::SeqCst);
    let sync = observer(&pool, proposal, refs.clone()).await;
    let task = tokio::spawn(async move { sync.run_once().await });
    refs.started.notified().await;
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO proposal_ref_observations(id,organization_id,proposal_id,repository_id,worker,attempt,prior_version,applied_version,repository_version,old_head,old_target,new_head,new_target,samples,ref_state,audit_id,event_id)
        SELECT $1,q.organization_id,q.proposal_id,q.repository_id,q.worker,q.attempt,q.proposal_version,q.proposal_version+1,q.repository_version,q.head_sha,q.target_sha,$3,$4,$5,'SYNCED',i.audit_id,i.event_id FROM proposal_ref_poll q JOIN review_check_intents i ON i.operation_id=$2 WHERE q.proposal_id=$6")
        .bind(id).bind(provider.operation).bind("3".repeat(40)).bind("4".repeat(40)).bind(serde_json::json!(["3".repeat(40),"4".repeat(40),"3".repeat(40),"4".repeat(40)])).bind(proposal).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE proposals SET head_sha=$2,target_sha=$3,version=version+1,active_review_snapshot_id=NULL WHERE id=$1").bind(proposal).bind("3".repeat(40)).bind("4".repeat(40)).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE proposal_ref_poll SET worker=NULL,leased_until=NULL,last_observation=$2,ref_state='SYNCED' WHERE proposal_id=$1").bind(proposal).bind(id).execute(&mut *tx).await.unwrap();
    let error = tx.commit().await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("exact proposal, audit, event and completed lease"),
        "{error}"
    );
    assert_eq!(state(&pool, proposal).await, before);
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    assert!(matches!(task.await.unwrap().unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_unknown_content_mutation_is_not_displaced_and_closed_proposals_are_not_observed(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let operation = Uuid::new_v4();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,state) SELECT $1,organization_id,id,owner_id,'COMMIT',$1::text,'synthetic external uncertainty','UNKNOWN' FROM proposals WHERE id=$2")
        .bind(operation).bind(proposal).execute(&pool).await.unwrap();
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM git_operations WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "UNKNOWN"
    );
    sqlx::query("UPDATE proposals SET state='CLOSED' WHERE id=$1")
        .bind(proposal)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(count(&pool, "proposal_ref_poll").await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn shutdown_leaves_read_only_work_reclaimable_and_restart_does_not_publish_the_cancelled_read(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    refs.blocked.store(true, Ordering::SeqCst);
    let sync = observer(&pool, proposal, refs.clone()).await;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { sync.run(stopped).await });
    refs.started.notified().await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state(&pool, proposal).await, before);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    let next = observer(&pool, proposal, refs).await;
    assert_eq!(next.run_once().await.unwrap(), W::Idle);
    sqlx::query("UPDATE proposal_ref_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(proposal).execute(&pool).await.unwrap();
    assert!(matches!(next.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(count(&pool, "proposal_ref_observations").await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_verified_partial_ref_change_invalidates_review_even_if_the_other_read_is_throttled(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(
        Ok(sha(3)),
        Err(GitError::RateLimited {
            retry_after_seconds: Some(17),
        }),
    );
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let after = state(&pool, proposal).await;
    assert_eq!(
        (&after.0, &after.1, after.2, after.3),
        (&before.0, &before.1, before.2 + 1, None)
    );
    let (kind, samples): (String, serde_json::Value) = sqlx::query_as(
        "SELECT ref_state,samples FROM proposal_ref_observations WHERE proposal_id=$1",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kind, "UNCONFIRMED");
    assert_eq!(
        samples,
        serde_json::json!(["3".repeat(40), false, false, false])
    );
    assert_eq!(count(&pool, "official_review_backoff").await, 1);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_failed_confirmation_keeps_verified_drift_but_never_applies_the_unconfirmed_sha(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(3)));
    refs.target
        .lock()
        .unwrap()
        .push_back(Err(GitError::ProviderUnavailable));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    let after = state(&pool, proposal).await;
    assert_eq!(
        (&after.0, &after.1, after.2, after.3),
        (&before.0, &before.1, before.2 + 1, None)
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT ref_state FROM proposal_ref_poll WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "UNCONFIRMED"
    );
    *refs.target.lock().unwrap() = VecDeque::from([Ok(sha(4))]);
    due(&pool, proposal).await;
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(state(&pool, proposal).await.1, "4".repeat(40));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_timed_out_ref_does_not_erase_a_verified_change_from_the_other_ref(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let before = state(&pool, proposal).await;
    let refs = Refs::new(Ok(sha(3)), Ok(sha(4)));
    refs.blocked.store(true, Ordering::SeqCst);
    let sync = observer(&pool, proposal, refs).await;
    assert!(
        matches!(tokio::time::timeout(Duration::from_secs(15),sync.run_once()).await.unwrap().unwrap(),W::Updated(p,_) if p==proposal)
    );
    let after = state(&pool, proposal).await;
    assert_eq!(
        (&after.0, &after.1, after.2, after.3),
        (&before.0, &before.1, before.2 + 1, None)
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason FROM proposal_ref_poll WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "TIMED_OUT"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_pollers_cannot_replace_an_unexpired_read_lease(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    refs.blocked.store(true, Ordering::SeqCst);
    let mut tasks = Vec::new();
    for _ in 0..16 {
        let sync = observer(&pool, proposal, refs.clone()).await;
        tasks.push(tokio::spawn(async move { sync.run_once().await }));
    }
    refs.started.notified().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.iter().filter(|t| t.is_finished()).count() != 15 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(refs.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i32>("SELECT attempt FROM proposal_ref_poll WHERE proposal_id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    let mut observed = 0;
    for task in tasks {
        match task.await.unwrap().unwrap() {
            W::Unchanged(p) => {
                assert_eq!(p, proposal);
                observed += 1;
            }
            W::Idle => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(observed, 1);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
}
