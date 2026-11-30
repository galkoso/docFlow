use super::evidence::{decision, fingerprint, publish};
use super::*;
use specspace_application::{
    discussion::{
        DiscussionRecorded, OpenThreadRequest, SnapshotAnchor, ThreadMutation,
        ThreadMutationRequest, ThreadOrigin,
    },
    official_review::ReviewDecision,
    product_question::{ChangeProductQuestion, CreateProductQuestion, ProductQuestionAction},
    review_configuration::ReviewArea,
};
use specspace_infrastructure::{
    discussions::{OpenAdmissionResult, PgDiscussions},
    product_questions::PgProductQuestions,
};
async fn version(pool: &PgPool, f: &Frame) -> i64 {
    sqlx::query_scalar("SELECT version FROM proposals WHERE id=$1")
        .bind(f.f.proposal)
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn approved(pool: &PgPool) -> Frame {
    let f = prepared(pool, false).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    publish(pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    decision(
        pool,
        &f,
        f.f.product,
        ReviewArea::Product,
        ReviewDecision::ApproveAll,
    )
    .await;
    publish(pool, &f, &dispatcher, f.f.product, "PENDING").await;
    decision(
        pool,
        &f,
        f.f.development,
        ReviewArea::Development,
        ReviewDecision::ApproveAll,
    )
    .await;
    publish(pool, &f, &dispatcher, f.f.development, "SUCCESS").await;
    f
}
async fn open_thread(pool: &PgPool, f: &Frame, snapshot: bool) -> DiscussionRecorded {
    let service = PgDiscussions::new(pool.clone());
    let origin = if snapshot {
        ThreadOrigin::Snapshot {
            snapshot_id: f.snapshot,
            expected_fingerprint: fingerprint(pool, f).await,
            anchor: SnapshotAnchor::Proposal {},
        }
    } else {
        ThreadOrigin::Proposal {
            expected_proposal_version: version(pool, f).await,
        }
    };
    let OpenAdmissionResult::Ready(admission) = service
        .admit_open(
            f.f.product,
            f.f.proposal,
            OpenThreadRequest {
                request_id: Uuid::new_v4(),
                origin,
                blocking: true,
                body: "PRIVATE BLOCKING DISCUSSION".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("new discussion")
    };
    service.complete_open(&admission, None).await.unwrap()
}
async fn change_thread(
    pool: &PgPool,
    f: &Frame,
    thread: Uuid,
    version: i64,
    mutation: ThreadMutation,
) {
    PgDiscussions::new(pool.clone())
        .mutate(
            f.f.product,
            f.f.proposal,
            thread,
            ThreadMutationRequest {
                request_id: Uuid::new_v4(),
                expected_thread_version: version,
                mutation,
            },
        )
        .await
        .unwrap();
}
async fn question(pool: &PgPool, f: &Frame) -> Uuid {
    PgProductQuestions::new(pool.clone())
        .create(
            f.f.owner,
            f.f.proposal,
            CreateProductQuestion {
                request_id: Uuid::new_v4(),
                expected_proposal_version: version(pool, f).await,
                text: "PRIVATE BLOCKING QUESTION".into(),
                blocking: true,
                proposed_answer: Some("PRIVATE UNAPPROVED SUGGESTION".into()),
            },
        )
        .await
        .unwrap()
        .question_id
}
async fn change_question(
    pool: &PgPool,
    f: &Frame,
    id: Uuid,
    actor: Uuid,
    version: i64,
    action: ProductQuestionAction,
) {
    PgProductQuestions::new(pool.clone())
        .change(
            actor,
            f.f.proposal,
            id,
            ChangeProductQuestion {
                request_id: Uuid::new_v4(),
                expected_version: version,
                action,
            },
        )
        .await
        .unwrap();
}
async fn event(pool: &PgPool, f: &Frame, kind: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM outbox WHERE entity_id=$1 AND event_type=$2 ORDER BY created_at DESC,id DESC LIMIT 1")
        .bind(f.f.proposal).bind(kind).fetch_one(pool).await.unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn discussion_open_tombstone_resolution_reopening_and_blocking_changes_refresh_current_checks(
    pool: PgPool,
) {
    let f = approved(&pool).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    let thread = open_thread(&pool, &f, true).await;
    let opened = publish(&pool, &f, &dispatcher, f.f.product, "PENDING").await;
    assert_eq!(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT snapshot_id FROM review_check_intents WHERE operation_id=$1"
        )
        .bind(opened)
        .fetch_one(&pool)
        .await
        .unwrap(),
        f.snapshot
    );
    change_thread(
        &pool,
        &f,
        thread.thread_id,
        1,
        ThreadMutation::Tombstone {
            comment_id: thread.comment_id.unwrap(),
            expected_comment_version: 1,
        },
    )
    .await;
    publish(&pool, &f, &dispatcher, f.f.product, "PENDING").await;
    change_thread(&pool, &f, thread.thread_id, 2, ThreadMutation::Resolve {}).await;
    publish(&pool, &f, &dispatcher, f.f.product, "SUCCESS").await;
    change_thread(&pool, &f, thread.thread_id, 3, ThreadMutation::Reopen {}).await;
    publish(&pool, &f, &dispatcher, f.f.product, "PENDING").await;
    change_thread(
        &pool,
        &f,
        thread.thread_id,
        4,
        ThreadMutation::SetBlocking { blocking: false },
    )
    .await;
    publish(&pool, &f, &dispatcher, f.f.product, "SUCCESS").await;
    assert_eq!(dispatcher.run_once().await.unwrap(), D::Idle);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM proposals WHERE id=$1")
            .bind(f.f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "IN_REVIEW"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn suggested_question_answers_do_not_restore_success_until_product_decides_and_reopening_revokes_it(
    pool: PgPool,
) {
    let f = approved(&pool).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    let q = question(&pool, &f).await;
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    change_question(
        &pool,
        &f,
        q,
        f.f.development,
        1,
        ProductQuestionAction::Propose {
            answer: "Another unapproved answer".into(),
        },
    )
    .await;
    publish(&pool, &f, &dispatcher, f.f.development, "PENDING").await;
    change_question(
        &pool,
        &f,
        q,
        f.f.product,
        2,
        ProductQuestionAction::Decide {
            answer: "Explicit Product decision".into(),
        },
    )
    .await;
    publish(&pool, &f, &dispatcher, f.f.product, "SUCCESS").await;
    change_question(&pool, &f, q, f.f.owner, 3, ProductQuestionAction::Reopen {}).await;
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    change_question(
        &pool,
        &f,
        q,
        f.f.product,
        4,
        ProductQuestionAction::SetBlocking { blocking: false },
    )
    .await;
    publish(&pool, &f, &dispatcher, f.f.product, "SUCCESS").await;
    assert_eq!(dispatcher.run_once().await.unwrap(), D::Idle);
}

#[sqlx::test(migrations = "../../migrations")]
async fn copied_blocker_payloads_actor_or_snapshot_overrides_and_foreign_proposal_envelopes_are_rejected_without_io(
    pool: PgPool,
) {
    let f = prepared(&pool, false).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    open_thread(&pool, &f, false).await;
    publish(&pool, &f, &dispatcher, f.f.product, "PENDING").await;
    question(&pool, &f).await;
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    let originals:Vec<(String,serde_json::Value)>=sqlx::query_as("SELECT event_type,payload FROM outbox WHERE entity_id=$1 AND event_type IN ('DISCUSSION_CHANGED','PRODUCT_QUESTION_CHANGED')").bind(f.f.proposal).fetch_all(&pool).await.unwrap();
    let reads = f.git.reads.load(Ordering::SeqCst);
    for (kind, payload) in originals {
        for (proposal, body) in [
            (f.f.proposal, payload.clone()),
            (Uuid::new_v4(), payload),
            (
                f.f.proposal,
                json!({"actor_id":f.f.owner,"snapshot_id":f.snapshot,"resolved":true}),
            ),
            (
                f.f.proposal,
                json!({"revision_id":"invalid","private":"PRIVATE BODY"}),
            ),
        ] {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO outbox(id,organization_id,entity_id,event_type,payload) VALUES($1,$2,$3,$4,$5)").bind(id).bind(f.f.org).bind(proposal).bind(&kind).bind(body).execute(&pool).await.unwrap();
            assert_eq!(dispatcher.run_once().await.unwrap(), D::Rejected(id));
            assert_eq!(dispatch_state(&pool, id).await.1, "PUBLICATION_INVALID");
        }
    }
    assert_eq!(f.git.reads.load(Ordering::SeqCst), reads);
}

#[sqlx::test(migrations = "../../migrations")]
async fn pre_review_blocker_events_skip_without_io_and_the_later_snapshot_publication_evaluates_them(
    pool: PgPool,
) {
    let (fixture, git, preparer) = crate::snapshots::setup(&pool).await;
    git.base_updated.store(true, Ordering::SeqCst);
    sqlx::query("UPDATE proposals SET base_sha=$2 WHERE id=$1")
        .bind(fixture.proposal)
        .bind(sha(2).as_str())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET check_app_id=7 WHERE id=$1")
        .bind(fixture.repository)
        .execute(&pool)
        .await
        .unwrap();
    let store = Arc::new(PgReviewChecks::new(
        pool.clone(),
        Arc::new(crate::snapshots::Factory {
            source: git.clone(),
            repository: fixture.repository,
        }),
    ));
    let mut f = Frame {
        f: fixture,
        git,
        snapshot: Uuid::nil(),
        event: Uuid::nil(),
        store,
    };
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    question(&pool, &f).await;
    let q = event(&pool, &f, "PRODUCT_QUESTION_CHANGED").await;
    open_thread(&pool, &f, false).await;
    let t = event(&pool, &f, "DISCUSSION_CHANGED").await;
    let reads = f.git.reads.load(Ordering::SeqCst);
    for id in [q, t] {
        assert_eq!(dispatcher.run_once().await.unwrap(), D::Skipped(id));
        assert_eq!(dispatch_state(&pool, id).await.1, "NO_REVIEW_SNAPSHOT");
    }
    assert_eq!(f.git.reads.load(Ordering::SeqCst), reads);
    assert_eq!(count(&pool, "review_check_intents").await, 0);
    let (lease, verified) = crate::snapshots::prepared(&pool, &f.f, &preparer, 2).await;
    f.snapshot = PgReviewSnapshots::new(pool.clone())
        .publish(&lease, &verified, &preparer)
        .await
        .unwrap()
        .snapshot_id;
    decision(
        &pool,
        &f,
        f.f.product,
        ReviewArea::Product,
        ReviewDecision::ApproveAll,
    )
    .await;
    decision(
        &pool,
        &f,
        f.f.development,
        ReviewArea::Development,
        ReviewDecision::ApproveAll,
    )
    .await;
    // Even with both approvals, the first real snapshot event sees the blockers.
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
}

#[sqlx::test(migrations = "../../migrations")]
async fn revoked_blocker_actors_and_closed_proposals_do_not_borrow_another_publishers_authority(
    pool: PgPool,
) {
    for closed in [false, true] {
        let f = prepared(&pool, false).await;
        let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
        publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
        open_thread(&pool, &f, false).await;
        let id = event(&pool, &f, "DISCUSSION_CHANGED").await;
        if closed {
            sqlx::query("UPDATE proposals SET state='CLOSED' WHERE id=$1")
                .bind(f.f.proposal)
                .execute(&pool)
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE memberships SET role='READER' WHERE user_id=$1")
                .bind(f.f.product)
                .execute(&pool)
                .await
                .unwrap();
        }
        let reads = f.git.reads.load(Ordering::SeqCst);
        assert_eq!(
            dispatcher.run_once().await.unwrap(),
            if closed {
                D::Skipped(id)
            } else {
                D::Deferred(id)
            }
        );
        assert_eq!(f.git.reads.load(Ordering::SeqCst), reads);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM review_check_intents WHERE source_event=$1"
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn losing_the_active_snapshot_during_provider_reads_skips_without_admitting_stale_blocker_proof(
    pool: PgPool,
) {
    let f = prepared(&pool, false).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    question(&pool, &f).await;
    let id = event(&pool, &f, "PRODUCT_QUESTION_CHANGED").await;
    let _ = tokio::time::timeout(Duration::from_millis(5), f.git.started.notified()).await;
    f.git.blocked.store(true, Ordering::SeqCst);
    let running = tokio::spawn(async move { dispatcher.run_once().await });
    tokio::time::timeout(Duration::from_secs(10), f.git.started.notified())
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET active_review_snapshot_id=NULL WHERE id=$1")
        .bind(f.f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    f.git.blocked.store(false, Ordering::SeqCst);
    f.git.release.notify_one();
    assert_eq!(running.await.unwrap().unwrap(), D::Skipped(id));
    assert_eq!(dispatch_state(&pool, id).await.1, "NO_REVIEW_SNAPSHOT");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM review_check_intents WHERE source_event=$1"
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_throttling_stays_on_the_observed_connection_when_the_active_snapshot_disappears(
    pool: PgPool,
) {
    let f = prepared(&pool, false).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    question(&pool, &f).await;
    let id = event(&pool, &f, "PRODUCT_QUESTION_CHANGED").await;
    let _ = tokio::time::timeout(Duration::from_millis(5), f.git.started.notified()).await;
    f.git.blocked.store(true, Ordering::SeqCst);
    let running = tokio::spawn(async move { dispatcher.run_once().await });
    tokio::time::timeout(Duration::from_secs(10), f.git.started.notified())
        .await
        .unwrap();
    // Let the authorized provider observation finish, then change the binding
    // while its delivery acknowledgement is blocked on this test-owned lock.
    let mut acknowledgement = pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *acknowledgement)
        .await
        .unwrap();
    sqlx::query("SELECT event_id FROM review_check_dispatch WHERE event_id=$1 FOR UPDATE")
        .bind(id)
        .execute(&mut *acknowledgement)
        .await
        .unwrap();
    *f.git.failure.lock().unwrap() = Some(GitError::RateLimited {
        retry_after_seconds: Some(17),
    });
    f.git.blocked.store(false, Ordering::SeqCst);
    f.git.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3),async {
        loop {
            if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)))").bind(blocker).fetch_one(&pool).await.unwrap() {break;}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    sqlx::query("UPDATE repositories SET remote_id='43',installation_id='8' WHERE id=$1")
        .bind(f.f.repository)
        .execute(&pool)
        .await
        .unwrap();
    // Repository rebinding clears the active snapshot through its normal trigger.
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT active_review_snapshot_id IS NULL FROM proposals WHERE id=$1"
        )
        .bind(f.f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap()
    );
    acknowledgement.commit().await.unwrap();
    assert_eq!(running.await.unwrap().unwrap(), D::Skipped(id));
    assert_eq!(sqlx::query_as::<_,(String,String)>("SELECT remote_id,installation_id FROM official_review_backoff WHERE organization_id=$1 AND repository_id=$2 AND until_at>clock_timestamp()").bind(f.f.org).bind(f.f.repository).fetch_all(&pool).await.unwrap(),vec![("42".into(),"7".into())]);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM review_check_intents WHERE source_event=$1"
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn an_outdated_anchored_blocker_evaluates_the_new_active_snapshot_instead_of_its_original_snapshot(
    pool: PgPool,
) {
    use specspace_application::{
        comparison_reader::ComparisonReader,
        review_configuration::{ReviewConfigurationRequest, ReviewSettings, ReviewerSelection},
        review_preparation::ReviewPreparer,
        review_submission::{ReviewSubmissionRequest, ValidatedReviewSubmission},
    };
    use specspace_infrastructure::{
        comparison_authorization::PgComparisonAuthorization,
        review_authorization::PgReviewAuthorization,
    };
    let mut f = prepared(&pool, false).await;
    let dispatcher = ReviewCheckDispatcher::new(f.store.clone());
    publish(&pool, &f, &dispatcher, f.f.owner, "PENDING").await;
    let old_snapshot = f.snapshot;
    let thread = open_thread(&pool, &f, true).await;
    PgReviewConfiguration::new(pool.clone())
        .update(
            f.f.owner,
            f.f.proposal,
            ReviewConfigurationRequest {
                request_id: Uuid::new_v4(),
                expected_head_sha: sha(1).as_str().into(),
                expected_proposal_version: version(&pool, &f).await,
                expected_configuration_version: 2,
                settings: ReviewSettings {
                    ui_impact: UiImpact::No,
                    ui_impact_reason: Some("Updated no-UI scope justification".into()),
                    assignments: vec![
                        ReviewerSelection {
                            reviewer_id: f.f.product,
                            domain: ReviewArea::Product,
                            required: true,
                        },
                        ReviewerSelection {
                            reviewer_id: f.f.development,
                            domain: ReviewArea::Development,
                            required: true,
                        },
                    ],
                },
            },
        )
        .await
        .unwrap();
    let source = Arc::new(crate::snapshots::Factory {
        source: f.git.clone(),
        repository: f.f.repository,
    });
    let reader = Arc::new(
        ComparisonReader::new(
            Arc::new(PgComparisonAuthorization::new(pool.clone())),
            source.clone(),
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let preparer = ReviewPreparer::new(
        Arc::new(PgReviewAuthorization::new(pool.clone())),
        reader,
        source,
        Duration::from_secs(30),
    )
    .unwrap();
    let submissions = PgReviewSubmissions::new(pool.clone());
    let input = ValidatedReviewSubmission::new(
        f.f.owner,
        f.f.proposal,
        ReviewSubmissionRequest {
            expected_head_sha: sha(1).as_str().into(),
            expected_target_sha: sha(2).as_str().into(),
            expected_proposal_version: version(&pool, &f).await,
            expected_configuration_version: 3,
            expected_policy_version: 1,
        },
    )
    .unwrap();
    submissions
        .reserve(
            &input,
            &IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap(),
        )
        .await
        .unwrap();
    let lease = submissions
        .claim(Uuid::new_v4(), 300)
        .await
        .unwrap()
        .unwrap();
    let bound = preparer.with_authorization(Arc::new(submissions.authorization(&lease)));
    let candidate = bound
        .prepare(f.f.owner, f.f.proposal, lease.expectation().clone())
        .await
        .unwrap();
    let verified = bound.verify_media(candidate).await.unwrap();
    f.snapshot = PgReviewSnapshots::new(pool.clone())
        .publish(&lease, &verified, &preparer)
        .await
        .unwrap()
        .snapshot_id;
    assert_ne!(f.snapshot, old_snapshot);
    decision(
        &pool,
        &f,
        f.f.product,
        ReviewArea::Product,
        ReviewDecision::ApproveAll,
    )
    .await;
    decision(
        &pool,
        &f,
        f.f.development,
        ReviewArea::Development,
        ReviewDecision::ApproveAll,
    )
    .await;
    let operation = publish(&pool, &f, &dispatcher, f.f.product, "PENDING").await;
    assert_eq!(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT snapshot_id FROM review_check_intents WHERE operation_id=$1"
        )
        .bind(operation)
        .fetch_one(&pool)
        .await
        .unwrap(),
        f.snapshot
    );
    assert_eq!(
        sqlx::query_scalar::<_, Uuid>("SELECT snapshot_id FROM discussion_threads WHERE id=$1")
            .bind(thread.thread_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        old_snapshot
    );
    // Drain the new snapshot publication and both votes: the old blocker still
    // applies to all of them, despite complete approval of the new snapshot.
    for actor in [f.f.owner, f.f.product, f.f.development] {
        publish(&pool, &f, &dispatcher, actor, "PENDING").await;
    }
    change_thread(&pool, &f, thread.thread_id, 1, ThreadMutation::Resolve {}).await;
    publish(&pool, &f, &dispatcher, f.f.product, "SUCCESS").await;
}
