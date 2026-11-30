use super::*;
use specspace_application::review_check_publication::{
    CheckInvalidation as R, CheckPublisher, CheckPurpose,
};
use specspace_infrastructure::review_checks::{CheckRecoveryMode, CheckStoreError as E};

async fn published(pool: &PgPool) -> (Arc<PgReviewChecks>, Arc<Provider>, ReviewCheckWorker, Uuid) {
    let (store, provider, worker, job, proposal) = setup_worker(pool, true, 0).await;
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    (store, provider, worker, proposal)
}
async fn revoke_actor(pool: &PgPool, provider: &Provider) {
    sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(pool)
        .await
        .unwrap();
}
async fn admin(pool: &PgPool, proposal: Uuid) -> Uuid {
    let org = sqlx::query_scalar("SELECT organization_id FROM proposals WHERE id=$1")
        .bind(proposal)
        .fetch_one(pool)
        .await
        .unwrap();
    user(pool, org, "ADMIN", vec![]).await
}
async fn proof_count(pool: &PgPool) -> i64 {
    count(pool, "review_check_revocations").await
}

#[sqlx::test(migrations = "../../migrations")]
async fn revoked_publishers_require_no_human_identity_to_permanently_fail_the_exact_known_run(
    pool: PgPool,
) {
    let (store, provider, worker, proposal) = published(&pool).await;
    assert!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .is_none()
    );
    revoke_actor(&pool, &provider).await;
    let reads = provider.git.reads.load(Ordering::SeqCst);
    let ticket = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    let operation = ticket.operation_id();
    assert_eq!(
        ticket.intent().source().publisher,
        CheckPublisher::SystemRevocation(operation)
    );
    assert_eq!(ticket.intent().result(), CheckResult::Failure);
    assert!(
        matches!(ticket.intent().purpose(),CheckPurpose::Invalidation {reason:R::AuthorityChanged,run,check_operation} if run.get()==81 && *check_operation==provider.operation)
    );
    assert!(sqlx::query_scalar::<_,bool>("SELECT i.actor_id IS NULL AND o.actor_id IS NULL AND i.revocation_id=i.operation_id FROM review_check_intents i JOIN git_operations o ON o.id=i.operation_id WHERE i.operation_id=$1").bind(operation).fetch_one(&pool).await.unwrap());
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    assert_eq!(provider.creates.load(Ordering::SeqCst), 1);
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
    assert_eq!(provider.git.reads.load(Ordering::SeqCst), reads);
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT bool_and(actor_id IS NULL) FROM audit_events WHERE operation_id=$1"
        )
        .bind(operation)
        .fetch_one(&pool)
        .await
        .unwrap()
    );
    sqlx::query("UPDATE memberships SET role='CONTRIBUTOR' WHERE user_id=$1")
        .bind(provider.actor)
        .execute(&pool)
        .await
        .unwrap();
    let replay = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.operation_id(), operation);
    assert_eq!(
        replay.intent().request_hash(),
        ticket.intent().request_hash()
    );
    assert_eq!(proof_count(&pool).await, 1);
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Idle);
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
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
async fn local_policy_refs_snapshot_reviewer_qualification_and_blockers_derive_their_own_revocation_reason(
    pool: PgPool,
) {
    for reason in [
        "POLICY_CHANGED",
        "HEAD_CHANGED",
        "TARGET_CHANGED",
        "SNAPSHOT_CHANGED",
        "AUTHORITY_CHANGED",
        "BLOCKERS_CHANGED",
        "VERSION_CHANGED",
    ] {
        let (store, provider, worker, proposal) = published(&pool).await;
        match reason {
            "POLICY_CHANGED" => {
                sqlx::query("UPDATE organizations SET policy_version=policy_version+1 WHERE id=(SELECT organization_id FROM proposals WHERE id=$1)").bind(proposal).execute(&pool).await.unwrap();
            }
            "HEAD_CHANGED" => {
                sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
                    .bind(proposal)
                    .bind(sha(3).as_str())
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "TARGET_CHANGED" => {
                sqlx::query("UPDATE proposals SET target_sha=$2,version=version+1 WHERE id=$1")
                    .bind(proposal)
                    .bind(sha(3).as_str())
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "SNAPSHOT_CHANGED" => {
                sqlx::query("UPDATE proposals SET state='CLOSED' WHERE id=$1")
                    .bind(proposal)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            "AUTHORITY_CHANGED" => {
                sqlx::query("UPDATE memberships SET review_domains=ARRAY[]::text[] WHERE user_id=(SELECT reviewer_id FROM official_reviews WHERE proposal_id=$1 AND domain='PRODUCT' LIMIT 1)").bind(proposal).execute(&pool).await.unwrap();
            }
            "VERSION_CHANGED" => {
                sqlx::query("UPDATE proposals SET version=version+1 WHERE id=$1")
                    .bind(proposal)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            _ => {
                use specspace_application::product_question::CreateProductQuestion;
                let version = sqlx::query_scalar("SELECT version FROM proposals WHERE id=$1")
                    .bind(proposal)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                specspace_infrastructure::product_questions::PgProductQuestions::new(pool.clone())
                    .create(
                        provider.actor,
                        proposal,
                        CreateProductQuestion {
                            request_id: Uuid::new_v4(),
                            expected_proposal_version: version,
                            text: "PRIVATE REVOCATION QUESTION".into(),
                            blocking: true,
                            proposed_answer: None,
                        },
                    )
                    .await
                    .unwrap();
            }
        }
        let reads = provider.git.reads.load(Ordering::SeqCst);
        let ticket = store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT reason FROM review_check_revocations WHERE id=$1"
            )
            .bind(ticket.operation_id())
            .fetch_one(&pool)
            .await
            .unwrap(),
            if reason == "VERSION_CHANGED" {
                "SNAPSHOT_CHANGED"
            } else {
                reason
            }
        );
        assert_eq!(
            worker.run_once().await.unwrap(),
            CheckWork::Completed(ticket.job_id)
        );
        assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
        assert_eq!(provider.git.reads.load(Ordering::SeqCst), reads);
    }
    assert_eq!(proof_count(&pool).await, 7);
}

#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_system_admissions_share_one_immutable_proof_and_humans_cannot_alias_their_operation(
    pool: PgPool,
) {
    let (store, provider, _, proposal) = published(&pool).await;
    revoke_actor(&pool, &provider).await;
    let (a, b) = tokio::join!(
        store.revoke_stale(provider.operation),
        store.revoke_stale(provider.operation)
    );
    let a = a.unwrap().unwrap();
    let b = b.unwrap().unwrap();
    assert_ne!(a.replayed, b.replayed);
    assert_eq!(a.operation_id(), b.operation_id());
    assert_eq!(proof_count(&pool).await, 1);
    let actor = admin(&pool, proposal).await;
    assert!(matches!(
        store
            .invalidate(
                actor,
                proposal,
                provider.operation,
                R::AuthorityChanged,
                a.operation_id()
            )
            .await,
        Err(E::IdempotencyMismatch)
    ));
    for sql in [
        "UPDATE review_check_revocations SET reason='HEAD_CHANGED' WHERE id=$1",
        "DELETE FROM review_check_revocations WHERE id=$1",
        "UPDATE review_check_intents SET actor_id=NULL WHERE operation_id=$1",
    ] {
        assert!(
            sqlx::query(sql)
                .bind(a.operation_id())
                .execute(&pool)
                .await
                .is_err()
        );
    }
    assert!(sqlx::query("UPDATE outbox SET payload='{}'::jsonb WHERE id=(SELECT event_id FROM review_check_revocations WHERE id=$1)").bind(a.operation_id()).execute(&pool).await.is_err());
    for patch in [
        serde_json::json!({"result":"SUCCESS"}),
        serde_json::json!({"purpose":"EVALUATION"}),
        serde_json::json!({"actor_id":actor}),
    ] {
        let error=sqlx::query("INSERT INTO review_check_intents SELECT (jsonb_populate_record(NULL::review_check_intents,to_jsonb(i)||$2::jsonb||jsonb_build_object('created_transaction',txid_current()))).* FROM review_check_intents i WHERE operation_id=$1")
            .bind(a.operation_id()).bind(patch).execute(&pool).await.unwrap_err();
        assert!(
            error.to_string().contains("exact revocation proof"),
            "{error}"
        );
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_effective_change_request_is_recorded_as_bounded_blocker_evidence_and_revokes_old_success(
    pool: PgPool,
) {
    use specspace_application::official_review::{OfficialReviewRequest, ReviewDecision};
    let (store, provider, worker, proposal) = published(&pool).await;
    let (snapshot,fp,repository):(Uuid,String,Uuid)=sqlx::query_as("SELECT snapshot_id,fingerprint,repository_id FROM review_check_intents WHERE operation_id=$1").bind(provider.operation).fetch_one(&pool).await.unwrap();
    let reviewer=sqlx::query_scalar("SELECT reviewer_id FROM official_reviews WHERE proposal_id=$1 AND domain='PRODUCT' LIMIT 1").bind(proposal).fetch_one(&pool).await.unwrap();
    specspace_infrastructure::official_reviews::PgOfficialReviews::new(pool.clone())
        .submit(
            reviewer,
            proposal,
            snapshot,
            OfficialReviewRequest {
                request_id: Uuid::new_v4(),
                expected_fingerprint: fp,
                domain: specspace_application::review_configuration::ReviewArea::Product,
                decision: ReviewDecision::RequestChanges,
                explanation: "PRIVATE NEW CHANGE REQUEST".into(),
            },
            &crate::snapshots::Factory {
                source: provider.git.clone(),
                repository,
            },
        )
        .await
        .unwrap();
    let ticket = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    let basis: serde_json::Value =
        sqlx::query_scalar("SELECT basis FROM review_check_revocations WHERE id=$1")
            .bind(ticket.operation_id())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(basis["reason"], "BLOCKERS_CHANGED");
    assert_eq!(basis["open_change_requests"], 1);
    assert!(!basis.to_string().contains("PRIVATE"));
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Failure);
}

#[sqlx::test(migrations = "../../migrations")]
async fn missing_runs_unchanged_facts_foreign_bindings_and_an_occupied_lane_cannot_create_system_proofs(
    pool: PgPool,
) {
    let (store, provider, worker, job, proposal) = setup_worker(&pool, true, 0).await;
    assert!(matches!(
        store.revoke_stale(Uuid::nil()).await,
        Err(E::Invalid)
    ));
    assert!(matches!(
        store.revoke_stale(Uuid::new_v4()).await,
        Err(E::NotFound)
    ));
    assert!(matches!(
        store.revoke_stale(provider.operation).await,
        Err(E::InvalidReceipt)
    ));
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Completed(job));
    assert!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .is_none()
    );
    let snapshot =
        sqlx::query_scalar("SELECT snapshot_id FROM review_check_intents WHERE operation_id=$1")
            .bind(provider.operation)
            .fetch_one(&pool)
            .await
            .unwrap();
    store
        .evaluate(provider.actor, proposal, snapshot, Uuid::new_v4())
        .await
        .unwrap();
    revoke_actor(&pool, &provider).await;
    assert!(matches!(
        store.revoke_stale(provider.operation).await,
        Err(E::Busy)
    ));
    assert_eq!(proof_count(&pool).await, 0);
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(proposal).execute(&pool).await.unwrap();
    assert!(matches!(
        store.revoke_stale(provider.operation).await,
        Err(E::Stale)
    ));
    assert_eq!(proof_count(&pool).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn revocation_audit_failure_rolls_back_the_proof_operation_and_job_together(pool: PgPool) {
    let (store, provider, worker, _) = published(&pool).await;
    revoke_actor(&pool, &provider).await;
    sqlx::raw_sql("CREATE FUNCTION reject_system_proof_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='REVIEW_CHECK_REVOCATION_PROVEN' THEN RAISE EXCEPTION 'synthetic proof audit failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_system_proof_audit BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION reject_system_proof_audit();").execute(&pool).await.unwrap();
    assert!(matches!(
        store.revoke_stale(provider.operation).await,
        Err(E::Unavailable)
    ));
    assert_eq!(proof_count(&pool).await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM git_operations WHERE actor_id IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(count(&pool, "review_check_intents").await, 1);
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Idle);
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Success);
}

#[sqlx::test(migrations = "../../migrations")]
async fn database_rejects_fabricated_negative_facts_or_a_null_actor_for_other_git_operations(
    pool: PgPool,
) {
    let (store, provider, _, proposal) = published(&pool).await;
    let org: Uuid = sqlx::query_scalar("SELECT organization_id FROM proposals WHERE id=$1")
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    let error=sqlx::query("INSERT INTO review_check_revocations(id,organization_id,proposal_id,target_operation,target_run_id,source_request_hash,reason,basis,authority_digest,audit_id,event_id) SELECT $1,organization_id,proposal_id,operation_id,81,request_hash,'AUTHORITY_CHANGED','{\"reason\":\"AUTHORITY_CHANGED\"}'::jsonb,authority_digest,$2,$3 FROM review_check_intents WHERE operation_id=$4")
        .bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(Uuid::new_v4()).bind(provider.operation).execute(&pool).await.unwrap_err();
    assert!(
        error.to_string().contains("proven current negative facts"),
        "{error}"
    );
    assert!(sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash) VALUES($1,$2,$3,NULL,'COMMIT',$1::text,'test')").bind(Uuid::new_v4()).bind(org).bind(proposal).execute(&pool).await.is_err());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash) VALUES($1,$2,$3,NULL,'REVIEW_CHECK',$1::text,'test')").bind(Uuid::new_v4()).bind(org).bind(proposal).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    assert!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(proof_count(&pool).await, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_history_and_unstarted_recovery_keep_system_authority_after_the_original_actor_is_revoked(
    pool: PgPool,
) {
    let (store, provider, worker, proposal) = published(&pool).await;
    revoke_actor(&pool, &provider).await;
    let ticket = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    let actor = admin(&pool, proposal).await;
    let status = store
        .status(actor, proposal, ticket.operation_id())
        .await
        .unwrap();
    assert_eq!(status.purpose, "INVALIDATION");
    assert_eq!(status.desired_result, "FAILURE");
    assert!(!status.provider_verified);
    provider.mode.store(6, Ordering::SeqCst);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Stopped(ticket.job_id)
    );
    provider.mode.store(0, Ordering::SeqCst);
    let request = Uuid::new_v4();
    let recovery = store
        .recover(
            actor,
            proposal,
            ticket.operation_id(),
            request,
            ticket.intent().request_hash(),
        )
        .await
        .unwrap();
    assert_eq!(recovery.mode, CheckRecoveryMode::RetryUnstarted);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    let replay = store
        .recover(
            actor,
            proposal,
            ticket.operation_id(),
            request,
            ticket.intent().request_hash(),
        )
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(
        store
            .revoke_stale(provider.operation)
            .await
            .unwrap()
            .unwrap()
            .intent()
            .source()
            .publisher,
        CheckPublisher::SystemRevocation(ticket.operation_id())
    );
    assert_eq!(provider.creates.load(Ordering::SeqCst), 1);
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_lost_system_failure_update_is_observed_after_recovery_without_a_second_patch(
    pool: PgPool,
) {
    let (store, provider, worker, proposal) = published(&pool).await;
    revoke_actor(&pool, &provider).await;
    let ticket = store
        .revoke_stale(provider.operation)
        .await
        .unwrap()
        .unwrap();
    provider.mode.store(2, Ordering::SeqCst);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Deferred(ticket.job_id)
    );
    retry(&pool, ticket.job_id).await;
    let lease = store.claim(Uuid::new_v4(), 60).await.unwrap().unwrap();
    store
        .defer(&lease, "CHECK_TEST_INTERRUPTION", None, None)
        .await
        .unwrap();
    let actor = admin(&pool, proposal).await;
    let recovery = store
        .recover(
            actor,
            proposal,
            ticket.operation_id(),
            Uuid::new_v4(),
            ticket.intent().request_hash(),
        )
        .await
        .unwrap();
    assert_eq!(recovery.mode, CheckRecoveryMode::ObserveStarted);
    provider.mode.store(0, Ordering::SeqCst);
    assert_eq!(
        worker.run_once().await.unwrap(),
        CheckWork::Completed(ticket.job_id)
    );
    assert_eq!(provider.updates.load(Ordering::SeqCst), 2);
    assert_eq!(provider.creates.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn actor_free_revocation_respects_the_shared_connection_cooldown_without_partial_admission(
    pool: PgPool,
) {
    let (store, provider, worker, _) = published(&pool).await;
    revoke_actor(&pool, &provider).await;
    sqlx::query("INSERT INTO official_review_backoff(organization_id,repository_id,remote_id,installation_id,until_at) SELECT organization_id,repository_id,remote_id::text,installation_id::text,clock_timestamp()+interval '17 seconds' FROM review_check_intents WHERE operation_id=$1")
        .bind(provider.operation).execute(&pool).await.unwrap();
    assert!(matches!(
        store.revoke_stale(provider.operation).await,
        Err(E::Cooldown(1..=17))
    ));
    assert_eq!(proof_count(&pool).await, 0);
    assert_eq!(count(&pool, "review_check_intents").await, 1);
    assert_eq!(worker.run_once().await.unwrap(), CheckWork::Idle);
    assert_eq!(provider.rows.lock().unwrap()[0].state, CheckState::Success);
}
