use super::*;
use specspace_application::review_check_publication::CheckInvalidation;
use specspace_infrastructure::review_checks::{
    CheckRevocationWork as W, ReviewCheckRevocationDispatcher,
};

async fn published(
    pool: &PgPool,
    approved: bool,
) -> (Arc<PgReviewChecks>, Arc<Provider>, ReviewCheckWorker, Uuid) {
    let (store, provider, worker, job, proposal) = setup_worker(pool, approved, 0).await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    (store, provider, worker, proposal)
}
async fn policy_change(pool: &PgPool, proposal: Uuid) {
    sqlx::query("UPDATE organizations SET policy_version=policy_version+1 WHERE id=(SELECT organization_id FROM proposals WHERE id=$1)")
        .bind(proposal).execute(pool).await.unwrap();
}
fn enqueued(work: W, expected: Uuid) -> (Uuid, Uuid) {
    match work {
        W::Enqueued {
            target,
            operation,
            job,
        } => {
            assert_eq!(target, expected);
            (operation, job)
        }
        other => panic!("expected revocation admission, got {other:?}"),
    }
}
async fn proofs(pool: &PgPool) -> i64 {
    count(pool, "review_check_revocations").await
}

#[sqlx::test(migrations = "../../migrations")]
async fn restored_authority_is_automatically_revoked_without_provider_reads_or_human_identity(
    pool: PgPool,
) {
    let (store, provider, worker, proposal) = published(&pool, true).await;
    let dispatcher = ReviewCheckRevocationDispatcher::new(store);
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE memberships SET role='CONTRIBUTOR' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let reads = provider.git.reads.load(Ordering::SeqCst);
    let lists = provider.lists.load(Ordering::SeqCst);
    let (operation, job) = enqueued(dispatcher.run_once().await.unwrap(), provider.operation);
    assert_eq!(provider.git.reads.load(Ordering::SeqCst), reads);
    assert_eq!(provider.lists.load(Ordering::SeqCst), lists);
    assert!(sqlx::query_scalar::<_,bool>("SELECT actor_id IS NULL AND result='FAILURE' AND purpose='INVALIDATION' FROM review_check_intents WHERE operation_id=$1").bind(operation).fetch_one(&pool).await.unwrap());
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    assert_eq!(proofs(&pool).await, 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM proposals WHERE id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "IN_REVIEW"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn recorded_policy_and_ref_changes_revoke_pending_or_success_checks_but_provider_only_drift_is_not_invented(
    pool: PgPool,
) {
    for approved in [false, true] {
        let (store, provider, worker, proposal) = published(&pool, approved).await;
        let dispatcher = ReviewCheckRevocationDispatcher::new(store);
        provider.git.target.store(3, Ordering::SeqCst);
        assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
        let reads = provider.git.reads.load(Ordering::SeqCst);
        let reason = if approved {
            sqlx::query("UPDATE proposals SET target_sha=$2 WHERE id=$1")
                .bind(proposal)
                .bind(sha(3).as_str())
                .execute(&pool)
                .await
                .unwrap();
            "TARGET_CHANGED"
        } else {
            policy_change(&pool, proposal).await;
            "POLICY_CHANGED"
        };
        let (operation, job) = enqueued(dispatcher.run_once().await.unwrap(), provider.operation);
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT reason FROM review_check_revocations WHERE id=$1"
            )
            .bind(operation)
            .fetch_one(&pool)
            .await
            .unwrap(),
            reason
        );
        assert_eq!(provider.git.reads.load(Ordering::SeqCst), reads);
        assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_dispatchers_and_restart_share_one_permanent_proof_and_job(pool: PgPool) {
    let (store, provider, worker, proposal) = published(&pool, true).await;
    policy_change(&pool, proposal).await;
    let a = ReviewCheckRevocationDispatcher::new(store.clone());
    let b = ReviewCheckRevocationDispatcher::new(store.clone());
    let (one, two) = tokio::join!(a.run_once(), b.run_once());
    let mut admitted = vec![];
    for result in [one, two] {
        match result.unwrap() {
            W::Enqueued {
                target,
                operation,
                job,
            } => {
                assert_eq!(target, provider.operation);
                admitted.push((operation, job));
            }
            W::Idle => {}
            other => panic!("unexpected concurrent result {other:?}"),
        }
    }
    assert!(!admitted.is_empty());
    assert!(admitted.iter().all(|v| v == &admitted[0]));
    assert_eq!(proofs(&pool).await, 1);
    let restarted = ReviewCheckRevocationDispatcher::new(store);
    assert_eq!(restarted.run_once().await.unwrap(), W::Idle);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(admitted[0].1)
    );
    assert_eq!(restarted.run_once().await.unwrap(), W::Idle);
    assert_eq!(provider.creates.load(Ordering::SeqCst), 1);
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn active_and_unknown_work_cannot_be_displaced_by_automatic_revocation(pool: PgPool) {
    let (store, provider, _, proposal) = published(&pool, true).await;
    let snapshot =
        sqlx::query_scalar("SELECT snapshot_id FROM review_check_intents WHERE operation_id=$1")
            .bind(provider.operation)
            .fetch_one(&pool)
            .await
            .unwrap();
    let next = store
        .evaluate(provider.actor, proposal, snapshot, Uuid::new_v4())
        .await
        .unwrap();
    policy_change(&pool, proposal).await;
    let dispatcher = ReviewCheckRevocationDispatcher::new(store.clone());
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    // Stop the unstarted stale reservation; the original known run is now eligible.
    let lease = store.claim(Uuid::new_v4(), 120).await.unwrap().unwrap();
    assert_eq!(lease.job_id(), next.job_id);
    store
        .defer(&lease, "CHECK_CONTEXT_CHANGED", None, None)
        .await
        .unwrap();
    let (_, job) = enqueued(dispatcher.run_once().await.unwrap(), provider.operation);
    let revocation = store.claim(Uuid::new_v4(), 120).await.unwrap().unwrap();
    assert_eq!(revocation.job_id(), job);
    let run = provider
        .rows
        .lock()
        .unwrap()
        .iter()
        .map(copy)
        .collect::<Vec<_>>();
    store.start_write(&revocation, &run, true).await.unwrap();
    store
        .defer(&revocation, "CHECK_PROVIDER_UNAVAILABLE", None, None)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM git_operations WHERE id=$1")
            .bind(revocation.operation_id())
            .fetch_one(&pool)
            .await
            .unwrap(),
        "UNKNOWN"
    );
    let markers = count(&pool, "review_check_writes").await;
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    assert_eq!(count(&pool, "review_check_writes").await, markers);
    assert_eq!(proofs(&pool).await, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn cooldowns_and_changed_bindings_do_not_starve_another_organization(pool: PgPool) {
    let (store, first, _, p1) = published(&pool, true).await;
    let (_, second, _, p2) = published(&pool, true).await;
    policy_change(&pool, p1).await;
    policy_change(&pool, p2).await;
    sqlx::query("INSERT INTO official_review_backoff(organization_id,repository_id,remote_id,installation_id,until_at) SELECT organization_id,repository_id,remote_id::text,installation_id::text,clock_timestamp()+interval '1 hour' FROM review_check_intents WHERE operation_id=$1")
        .bind(first.operation).execute(&pool).await.unwrap();
    let dispatcher = ReviewCheckRevocationDispatcher::new(store);
    enqueued(dispatcher.run_once().await.unwrap(), second.operation);
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    sqlx::query("DELETE FROM official_review_backoff")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(p1).execute(&pool).await.unwrap();
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(p1).execute(&pool).await.unwrap();
    enqueued(dispatcher.run_once().await.unwrap(), first.operation);
    assert_eq!(proofs(&pool).await, 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn audit_failure_rolls_back_admission_and_persistent_backoff_allows_other_work_then_safe_retry(
    pool: PgPool,
) {
    let (store, first, _, p1) = published(&pool, true).await;
    let (_, second, _, p2) = published(&pool, true).await;
    policy_change(&pool, p1).await;
    policy_change(&pool, p2).await;
    sqlx::raw_sql(&format!("CREATE FUNCTION reject_auto_revocation() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='REVIEW_CHECK_REVOCATION_PROVEN' AND NEW.entity_id='{p1}'::uuid THEN RAISE EXCEPTION 'synthetic audit failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_auto_revocation BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION reject_auto_revocation();")).execute(&pool).await.unwrap();
    let dispatcher = ReviewCheckRevocationDispatcher::new(store.clone());
    assert_eq!(
        dispatcher.run_once().await.unwrap(),
        W::Deferred(first.operation)
    );
    assert_eq!(proofs(&pool).await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT reason FROM review_check_revocation_backoff WHERE target_operation=$1"
        )
        .bind(first.operation)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "UNAVAILABLE"
    );
    let restarted = ReviewCheckRevocationDispatcher::new(store);
    enqueued(restarted.run_once().await.unwrap(), second.operation);
    sqlx::raw_sql("DROP TRIGGER reject_auto_revocation ON audit_events; UPDATE review_check_revocation_backoff SET until_at=clock_timestamp()-interval '1 second'").execute(&pool).await.unwrap();
    enqueued(restarted.run_once().await.unwrap(), first.operation);
    assert_eq!(proofs(&pool).await, 2);
    assert_eq!(count(&pool, "review_check_intents").await, 4);
}

#[sqlx::test(migrations = "../../migrations")]
async fn already_recorded_human_failure_is_not_replaced_by_an_automatic_proof(pool: PgPool) {
    let (store, provider, worker, proposal) = published(&pool, true).await;
    sqlx::query("UPDATE memberships SET role='MAINTAINER' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(&pool)
        .await
        .unwrap();
    let ticket = store
        .invalidate(
            provider.actor,
            proposal,
            provider.operation,
            CheckInvalidation::AuthorityChanged,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    policy_change(&pool, proposal).await;
    assert!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .is_none()
    );
    let dispatcher = ReviewCheckRevocationDispatcher::new(store);
    assert_eq!(dispatcher.run_once().await.unwrap(), W::Idle);
    assert_eq!(proofs(&pool).await, 0);
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_stopped_dispatcher_does_not_start_admission_or_detach_work(pool: PgPool) {
    let (store, _, _, proposal) = published(&pool, true).await;
    policy_change(&pool, proposal).await;
    let dispatcher = ReviewCheckRevocationDispatcher::new(store);
    let (_, stopped) = tokio::sync::watch::channel(true);
    tokio::time::timeout(std::time::Duration::from_secs(1), dispatcher.run(stopped))
        .await
        .unwrap();
    assert_eq!(proofs(&pool).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn shutdown_cancels_a_blocked_admission_and_cannot_commit_after_the_lock_is_released(
    pool: PgPool,
) {
    let (store, _, _, proposal) = published(&pool, true).await;
    policy_change(&pool, proposal).await;
    let mut barrier = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM proposals WHERE id=$1 FOR UPDATE")
        .bind(proposal)
        .execute(&mut *barrier)
        .await
        .unwrap();
    let dispatcher = ReviewCheckRevocationDispatcher::new(store);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { dispatcher.run(stopped).await });
    tokio::time::timeout(std::time::Duration::from_secs(5),async {
        loop {
            let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT id FROM proposals WHERE organization_id=%')").fetch_one(&pool).await.unwrap();
            if blocked {break;}
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    barrier.commit().await.unwrap();
    assert_eq!(proofs(&pool).await, 0);
    assert_eq!(count(&pool, "review_check_intents").await, 1);
}
