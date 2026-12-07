use specspace_application::{
    ai_bundle::{BUNDLE_SCHEMA_VERSION, BundleCoverageIndex, BundleScope, INSTRUCTIONS_VERSION},
    proposal::IdempotencyKey,
};
use specspace_infrastructure::ai_bundles::{BundleExportError, BundleExportRequest, PgAiBundles};
use sqlx::PgPool;
use uuid::Uuid;

struct Fixture {
    actor: Uuid,
    proposal: Uuid,
    head: String,
}
async fn fixture(pool: &PgPool) -> Fixture {
    let (org, actor, team, repository, proposal) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let (base, head, target) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Bundle export test')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'bundle-test',$1::text,'Bundle tester')")
        .bind(actor).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,'CONTRIBUTOR')",
    )
    .bind(org)
    .bind(actor)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Bundle team')")
        .bind(team)
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id,current_main_sha) VALUES($1,$2,'GITHUB','9403','9404',$3)")
        .bind(repository).bind(org).bind(&target).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,branch,owner_id,author_id,team_id,state,description,ui_impact,base_sha,head_sha,target_sha) VALUES($1,$2,$3,'Bundle proposal','change/bundle-export',$4,$4,$5,'DRAFT','Proposal for an external review bundle','UNDECIDED',$6,$7,$8)")
        .bind(proposal).bind(org).bind(repository).bind(actor).bind(team).bind(&base).bind(&head).bind(target).execute(pool).await.unwrap();
    Fixture {
        actor,
        proposal,
        head,
    }
}
fn request(f: &Fixture, ids: Vec<String>) -> BundleExportRequest {
    BundleExportRequest {
        proposal_id: f.proposal,
        actor_id: f.actor,
        expected_head_sha: f.head.clone(),
        scope: if ids.is_empty() {
            BundleScope::Full
        } else {
            BundleScope::Related
        },
        related_document_ids: ids,
        coverage_index: None,
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn export_reservation_is_atomic_idempotent_and_head_pinned(pool: PgPool) {
    let f = fixture(&pool).await;
    let query_pool = pool.clone();
    let store = PgAiBundles::new(pool);
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let first = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    assert_eq!(first.state, "PREPARING");
    assert!(!first.replayed);
    let replay = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    assert_eq!(replay.bundle_id, first.bundle_id);
    assert!(replay.replayed);
    assert!(matches!(
        store
            .reserve(&request(&f, vec!["DOC-OTHER".into()]), &key)
            .await,
        Err(BundleExportError::IdempotencyMismatch)
    ));
    let mut stale = request(&f, vec![]);
    stale.expected_head_sha = "d".repeat(40);
    let other_key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    assert!(matches!(
        store.reserve(&stale, &other_key).await,
        Err(BundleExportError::Stale)
    ));
    let rows: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM export_bundles WHERE id=$1),(SELECT count(*) FROM audit_events WHERE entity_id=$2 AND action='AI_BUNDLE_EXPORT_RESERVED'),(SELECT count(*) FROM outbox WHERE entity_id=$2 AND event_type='AI_BUNDLE_EXPORT_RESERVED')")
        .bind(first.bundle_id).bind(f.proposal).fetch_one(&query_pool).await.unwrap();
    assert_eq!(rows, (1, 1, 1));
}

#[sqlx::test(migrations = "../../migrations")]
async fn disabled_external_export_policy_blocks_preview_and_reservation(pool: PgPool) {
    let f = fixture(&pool).await;
    sqlx::query("UPDATE organizations SET external_ai_export_enabled=false WHERE id=(SELECT organization_id FROM proposals WHERE id=$1)")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    let store = PgAiBundles::new(pool);
    let request = request(&f, vec![]);
    assert!(matches!(
        store.preview_export(&request).await,
        Err(BundleExportError::PolicyDisabled)
    ));
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    assert_eq!(
        store.reserve(&request, &key).await,
        Err(BundleExportError::PolicyDisabled)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn disabling_external_export_fences_in_flight_worker_publication(pool: PgPool) {
    use specspace_infrastructure::ai_bundles::{BundleExportResult, BundleLeaseError};

    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool.clone());
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let ticket = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    let lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    sqlx::query("UPDATE organizations SET external_ai_export_enabled=false WHERE id=(SELECT organization_id FROM proposals WHERE id=$1)")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!store.authorize(&lease).await.unwrap());
    assert_eq!(
        store
            .complete(
                &lease,
                BundleExportResult {
                    manifest: serde_json::json!({"bundle_id":ticket.bundle_id}),
                    manifest_hash: "e".repeat(64),
                    storage_key: format!("specspace/exports/{}.zip", ticket.bundle_id),
                    archive_bytes: 100,
                    file_count: 1,
                    character_count: 10,
                },
            )
            .await,
        Err(BundleLeaseError::LeaseLost)
    );
    let status: String = sqlx::query_scalar("SELECT status FROM export_bundles WHERE id=$1")
        .bind(ticket.bundle_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "PREPARING");
}

#[sqlx::test(migrations = "../../migrations")]
async fn related_group_export_pins_the_same_coverage_index_in_preview_and_worker_lease(
    pool: PgPool,
) {
    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool);
    let mut request = request(&f, vec!["DOC-A".into()]);
    request.coverage_index = Some(BundleCoverageIndex {
        groups: vec![vec!["DOC-A".into()], vec!["DOC-B".into()]],
        group_number: 1,
    });
    let preview = store.preview_export(&request).await.unwrap();
    let preview_index = preview.proposal_context["coverage_index_markdown"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(preview_index.contains("Current group: 1/2"));

    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let accepted = store.reserve(&request, &key).await.unwrap();
    let lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    assert_eq!(lease.bundle_id, accepted.bundle_id);
    assert_eq!(
        lease.proposal_context["coverage_index_markdown"],
        preview_index
    );

    let mut mismatched = request.clone();
    mismatched.coverage_index.as_mut().unwrap().group_number = 2;
    let mismatch_key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    assert_eq!(
        store.reserve(&mismatched, &mismatch_key).await,
        Err(BundleExportError::Invalid)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn export_pins_proposal_context_and_renews_expired_snapshot_after_head_advance(pool: PgPool) {
    use specspace_infrastructure::ai_bundles::BundleExportResult;

    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool.clone());
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let original = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    let original_versions: (String, String) = sqlx::query_as(
        "SELECT schema_version,instructions_version FROM export_bundles WHERE id=$1",
    )
    .bind(original.bundle_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(original_versions.0, BUNDLE_SCHEMA_VERSION);
    assert_eq!(original_versions.1, INSTRUCTIONS_VERSION);
    sqlx::query("UPDATE proposals SET title='Changed after reservation' WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    let lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    assert_eq!(lease.proposal_context["title"], "Bundle proposal");
    store
        .complete(
            &lease,
            BundleExportResult {
                manifest: serde_json::json!({"bundle_id":original.bundle_id}),
                manifest_hash: "e".repeat(64),
                storage_key: "specspace/exports/expired.zip".into(),
                archive_bytes: 100,
                file_count: 1,
                character_count: 10,
            },
        )
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("ALTER TABLE export_bundles DISABLE TRIGGER export_bundle_update")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE export_bundles SET expires_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(original.bundle_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("ALTER TABLE export_bundles ENABLE TRIGGER export_bundle_update")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        store
            .expire_export(original.bundle_id, "specspace/exports/expired.zip")
            .await
            .unwrap()
    );

    sqlx::query("UPDATE proposals SET base_sha=$2,head_sha=$3,version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .bind("d".repeat(40))
        .bind("e".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
    let renewal_key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let renewed = store
        .renew(f.actor, f.proposal, original.bundle_id, &renewal_key)
        .await
        .unwrap();
    assert_ne!(renewed.bundle_id, original.bundle_id);
    let renewed_versions: (String, String) = sqlx::query_as(
        "SELECT schema_version,instructions_version FROM export_bundles WHERE id=$1",
    )
    .bind(renewed.bundle_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(renewed_versions.0, BUNDLE_SCHEMA_VERSION);
    assert_eq!(renewed_versions.1, INSTRUCTIONS_VERSION);
    let renewed_lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    assert_eq!(renewed_lease.bundle_id, renewed.bundle_id);
    assert_eq!(renewed_lease.renewal_of, Some(original.bundle_id));
    assert_eq!(renewed_lease.head_sha, f.head);
    assert_eq!(renewed_lease.proposal_context["title"], "Bundle proposal");
    assert!(store.authorize(&renewed_lease).await.unwrap());
    store
        .complete(
            &renewed_lease,
            BundleExportResult {
                manifest: serde_json::json!({"bundle_id":renewed.bundle_id}),
                manifest_hash: "f".repeat(64),
                storage_key: "specspace/exports/renewed.zip".into(),
                archive_bytes: 100,
                file_count: 1,
                character_count: 10,
            },
        )
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn export_worker_lease_fences_publication_and_preserves_failure_state(pool: PgPool) {
    use specspace_infrastructure::ai_bundles::{BundleExportResult, BundleLeaseError};

    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool.clone());
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let ticket = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    let worker = Uuid::new_v4();
    let lease = store.claim(worker).await.unwrap().unwrap();
    assert_eq!(lease.bundle_id, ticket.bundle_id);
    assert_eq!(lease.attempt, 1);
    assert!(store.claim(Uuid::new_v4()).await.unwrap().is_none());
    store.heartbeat(&lease).await.unwrap();
    assert!(store.authorize(&lease).await.unwrap());

    sqlx::query("UPDATE proposals SET head_sha=$2 WHERE id=$1")
        .bind(f.proposal)
        .bind("d".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
    let result = BundleExportResult {
        manifest: serde_json::json!({"bundle_id":ticket.bundle_id}),
        manifest_hash: "e".repeat(64),
        storage_key: format!("specspace/exports/{}.zip", ticket.bundle_id),
        archive_bytes: 100,
        file_count: 1,
        character_count: 10,
    };
    assert!(!store.authorize(&lease).await.unwrap());
    assert_eq!(
        store.complete(&lease, result).await,
        Err(BundleLeaseError::LeaseLost)
    );
    store
        .fail(&lease, "EXPORT_SNAPSHOT_INVALID", false, true)
        .await
        .unwrap();
    let state: (String, String) = sqlx::query_as(
        "SELECT b.status,j.state FROM export_bundles b JOIN jobs j ON j.id=b.job_id WHERE b.id=$1",
    )
    .bind(ticket.bundle_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state, ("REVOKED".into(), "CANCELLED".into()));
}

#[sqlx::test(migrations = "../../migrations")]
async fn export_worker_completes_ready_bundle_under_live_fence(pool: PgPool) {
    use specspace_infrastructure::ai_bundles::BundleExportResult;

    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool.clone());
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let ticket = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    let lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    let manifest = serde_json::json!({"bundle_id":ticket.bundle_id});
    store
        .complete(
            &lease,
            BundleExportResult {
                manifest: manifest.clone(),
                manifest_hash: "e".repeat(64),
                storage_key: format!("specspace/exports/{}.zip", ticket.bundle_id),
                archive_bytes: 100,
                file_count: 1,
                character_count: 10,
            },
        )
        .await
        .unwrap();
    let row: (String, String, String) = sqlx::query_as("SELECT b.status,j.state,b.storage_key FROM export_bundles b JOIN jobs j ON j.id=b.job_id WHERE b.id=$1")
        .bind(ticket.bundle_id).fetch_one(&pool).await.unwrap();
    assert_eq!(
        row,
        (
            "READY".into(),
            "SUCCEEDED".into(),
            format!("specspace/exports/{}.zip", ticket.bundle_id)
        )
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn import_sessions_bind_scope_and_replay_previously_applied_result(pool: PgPool) {
    use specspace_application::{
        ai_import::ImportedQuestion,
        product_question::{ChangeProductQuestion, CreateProductQuestion, ProductQuestionAction},
    };
    use specspace_infrastructure::ai_bundles::BundleExportResult;
    use specspace_infrastructure::product_questions::PgProductQuestions;
    let f = fixture(&pool).await;
    let store = PgAiBundles::new(pool.clone());
    let key = IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap();
    let ticket = store.reserve(&request(&f, vec![]), &key).await.unwrap();
    let lease = store.claim(Uuid::new_v4()).await.unwrap().unwrap();
    store
        .complete(
            &lease,
            BundleExportResult {
                manifest: serde_json::json!({"bundle_id":ticket.bundle_id}),
                manifest_hash: "e".repeat(64),
                storage_key: "specspace/exports/bundle.zip".into(),
                archive_bytes: 100,
                file_count: 1,
                character_count: 10,
            },
        )
        .await
        .unwrap();
    let staged = store
        .stage_import(
            f.actor,
            f.proposal,
            ticket.bundle_id,
            None,
            &"f".repeat(64),
            "specspace/imports/a.zip",
            &f.head,
            serde_json::json!([]),
        )
        .await
        .unwrap();
    assert!(!staged.1);
    let evidence:(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM audit_events WHERE action='AI_IMPORT_STAGED' AND after_ref=$1::text),(SELECT count(*) FROM outbox WHERE event_type='AI_IMPORT_STAGED' AND payload->>'import_session_id'=$1::text)").bind(staged.0).fetch_one(&pool).await.unwrap();
    assert_eq!(evidence, (1, 1));
    store
        .set_preview(staged.0, f.actor, &"a".repeat(64), serde_json::json!([]))
        .await
        .unwrap();
    let questions = PgProductQuestions::new(pool.clone());
    let original = questions
        .create(
            f.actor,
            f.proposal,
            CreateProductQuestion {
                request_id: Uuid::new_v4(),
                expected_proposal_version: 1,
                text: "How long should imports be retained?".into(),
                blocking: false,
                proposed_answer: Some("Retain indefinitely.".into()),
            },
        )
        .await
        .unwrap();
    sqlx::query(
        "UPDATE memberships SET role='REVIEWER',review_domains=ARRAY['PRODUCT'] WHERE user_id=$1",
    )
    .bind(f.actor)
    .execute(&pool)
    .await
    .unwrap();
    questions
        .change(
            f.actor,
            f.proposal,
            original.question_id,
            ChangeProductQuestion {
                request_id: Uuid::new_v4(),
                expected_version: 1,
                action: ProductQuestionAction::Decide {
                    answer: "Retain indefinitely.".into(),
                },
            },
        )
        .await
        .unwrap();
    let (organization, version, branch): (Uuid, i64, String) =
        sqlx::query_as("SELECT organization_id,version,branch FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha,state) VALUES($1,$2,$3,$4,'IMPORT_APPLY',$5,$6,$7,'RUNNING')")
        .bind(staged.0).bind(organization).bind(f.proposal).bind(f.actor)
        .bind(format!("ai-import:{}",staged.0)).bind("c".repeat(64)).bind(&f.head)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO ai_import_apply_intents(session_id,organization_id,proposal_id,actor_id,branch,expected_head_sha,expected_version,preview_digest,expected_tree) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(staged.0).bind(organization).bind(f.proposal).bind(f.actor).bind(branch)
        .bind(&f.head).bind(version).bind("a".repeat(64))
        .bind(serde_json::json!([{"path":"docs/a.md","blob_sha":"d".repeat(40),"size":1,"mode":"REGULAR"}]))
        .execute(&pool).await.unwrap();
    assert!(sqlx::query("UPDATE ai_import_apply_intents SET expected_version=expected_version+1 WHERE session_id=$1")
        .bind(staged.0).execute(&pool).await.is_err());
    assert!(
        store
            .mark_import_applied(staged.0, f.actor, &"a".repeat(64), &f.head)
            .await
            .unwrap()
    );
    let suggestion = ImportedQuestion {
        id: "ai-question-1".into(),
        kind: "QUESTION".into(),
        text: "Should access expire automatically?".into(),
        blocking: true,
        proposed_answer: Some("After 24 hours.".into()),
    };
    let unchanged_decision = ImportedQuestion {
        id: format!("decision:{}", original.question_id),
        kind: "DECISION".into(),
        text: "How long should imports be retained?".into(),
        blocking: true,
        proposed_answer: Some("Retain indefinitely.".into()),
    };
    let mut tx = pool.begin().await.unwrap();
    PgProductQuestions::import_selected_in_transaction(
        &mut tx,
        f.actor,
        f.proposal,
        staged.0,
        &[suggestion.clone(), unchanged_decision.clone()],
    )
    .await
    .unwrap();
    PgProductQuestions::import_selected_in_transaction(
        &mut tx,
        f.actor,
        f.proposal,
        staged.0,
        &[suggestion.clone(), unchanged_decision.clone()],
    )
    .await
    .unwrap();
    let changed_suggestion = ImportedQuestion {
        text: "A different question under the same source identity".into(),
        ..suggestion.clone()
    };
    assert!(matches!(
        PgProductQuestions::import_selected_in_transaction(
            &mut tx,
            f.actor,
            f.proposal,
            staged.0,
            std::slice::from_ref(&changed_suggestion),
        )
        .await,
        Err(specspace_infrastructure::product_questions::ProductQuestionError::IdempotencyMismatch)
    ));
    let changed_decision = ImportedQuestion {
        proposed_answer: Some("Retain for 30 days.".into()),
        ..unchanged_decision
    };
    PgProductQuestions::import_selected_in_transaction(
        &mut tx,
        f.actor,
        f.proposal,
        staged.0,
        std::slice::from_ref(&changed_decision),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let imported: (String, String, Option<Uuid>, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT q.source,q.source_item_id,q.source_reference,r.state,r.decided_by FROM product_questions q JOIN product_question_revisions r ON r.id=q.opening_revision WHERE q.source_reference=$1 AND q.source_item_id='ai-question-1'",
    )
    .bind(staged.0)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        imported,
        (
            "IMPORTED".into(),
            "ai-question-1".into(),
            Some(staged.0),
            Some("PROPOSED".into()),
            None
        )
    );
    let imported_count:i64=sqlx::query_scalar("SELECT count(*) FROM product_questions WHERE source_reference=$1 AND source_item_id='ai-question-1'").bind(staged.0).fetch_one(&pool).await.unwrap();
    assert_eq!(imported_count, 1);
    let imported_decision: (String, bool, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT r.state,r.blocking,r.answer,r.decided_by FROM product_questions q JOIN product_question_revisions r ON r.id=q.opening_revision WHERE q.source_reference=$1 AND q.source_item_id=$2",
    ).bind(staged.0).bind(format!("decision:{}", original.question_id)).fetch_one(&pool).await.unwrap();
    assert_eq!(
        imported_decision,
        (
            "PROPOSED".into(),
            false,
            Some("Retain for 30 days.".into()),
            None
        )
    );
    let replay = store
        .stage_import(
            f.actor,
            f.proposal,
            ticket.bundle_id,
            None,
            &"f".repeat(64),
            "specspace/imports/retry.zip",
            &f.head,
            serde_json::json!([]),
        )
        .await
        .unwrap();
    assert_eq!(replay, (staged.0, true));
    let other = store
        .stage_import(
            Uuid::new_v4(),
            f.proposal,
            ticket.bundle_id,
            None,
            &"1".repeat(64),
            "specspace/imports/foreign.zip",
            &f.head,
            serde_json::json!([]),
        )
        .await;
    assert!(matches!(other, Err(BundleExportError::NotFound)));
    let staged_before_policy_change = store
        .stage_import(
            f.actor,
            f.proposal,
            ticket.bundle_id,
            None,
            &"2".repeat(64),
            "specspace/imports/policy-change.zip",
            &f.head,
            serde_json::json!([]),
        )
        .await
        .unwrap();
    assert!(!staged_before_policy_change.1);
    store
        .set_preview(
            staged_before_policy_change.0,
            f.actor,
            &"3".repeat(64),
            serde_json::json!([]),
        )
        .await
        .unwrap();
    assert!(
        store
            .import_session(f.actor, f.proposal, staged_before_policy_change.0)
            .await
            .unwrap()
            .is_some()
    );
    sqlx::query(
        "UPDATE organizations SET policy_version=policy_version+1 WHERE id=(SELECT organization_id FROM proposals WHERE id=$1)",
    )
    .bind(f.proposal)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        store
            .import_bundle(f.actor, f.proposal, ticket.bundle_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .import_session(f.actor, f.proposal, staged_before_policy_change.0)
            .await
            .unwrap()
            .is_none()
    );
}
