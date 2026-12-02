use super::*;
use specspace_infrastructure::pr_lifecycle::{ProviderWorkflowDispatcher, ProviderWorkflowWork};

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
    sqlx::query("UPDATE proposals SET state='APPROVED',version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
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
async fn in_flight_and_unknown_content_operations_and_merging_are_preserved(pool: PgPool) {
    let (f, provider, _, observer) = setup_observer(&pool, true).await;
    provider.mode.store(2, Ordering::SeqCst);
    observer.run_once().await.unwrap();
    let before = frame(&pool, f.proposal).await;
    let op = Uuid::new_v4();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash) VALUES($1,$2,$3,$4,'MERGE','synthetic-merge','synthetic-hash')")
        .bind(op).bind(f.org).bind(f.proposal).bind(f.owner).execute(&pool).await.unwrap();
    for state in ["PENDING", "RUNNING", "UNKNOWN"] {
        sqlx::query("UPDATE git_operations SET state=$2 WHERE id=$1")
            .bind(op)
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        idle(&pool).await;
        assert_eq!(frame(&pool, f.proposal).await, before);
    }
    sqlx::query("UPDATE git_operations SET state='FAILED' WHERE id=$1")
        .bind(op)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='MERGING',version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    observer.run_once().await.unwrap();
    idle(&pool).await;
    assert_eq!(frame(&pool, f.proposal).await["state"], "MERGING");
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
