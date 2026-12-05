use specspace_application::{ai_bundle::BundleScope, proposal::IdempotencyKey};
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
