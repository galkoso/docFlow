use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use specspace_api::{AppState, router};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;
const KEY: &[u8] = b"synthetic webhook integration secret";
const BODY: &str = r#"{"repository":{"id":42},"installation":{"id":7},"after":"untrusted payload SHA","sender":{"login":"private synthetic body"}}"#;
async fn repository(pool: &PgPool, remote: &str, installation: &str) -> (Uuid, Uuid) {
    let (org, repo) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Synthetic webhook organization')")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id) VALUES($1,$2,'GITHUB',$3,$4)").bind(repo).bind(org).bind(remote).bind(installation).execute(pool).await.unwrap();
    (org, repo)
}
fn app(pool: &PgPool) -> Router {
    let mut state = AppState::new(pool.clone());
    state.configure_github_webhooks(KEY).unwrap();
    router(state)
}
async fn deliver(app: &Router, id: Uuid, body: &str, event: &str) -> StatusCode {
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY).unwrap();
    mac.update(body.as_bytes());
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/webhooks/git/github")
                .header("content-type", "application/json")
                .header("x-github-event", event)
                .header("x-github-delivery", id.to_string())
                .header(
                    "x-hub-signature-256",
                    format!("sha256={:x}", mac.finalize().into_bytes()),
                )
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}
async fn wake(pool: &PgPool, repo: Uuid) -> i64 {
    sqlx::query_scalar("SELECT ref_wake_version FROM repositories WHERE id=$1")
        .bind(repo)
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn receipts(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM github_webhook_deliveries")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn signed_delivery_is_durable_actor_free_private_and_exactly_idempotent(pool: PgPool) {
    let (_, repo) = repository(&pool, "42", "7").await;
    let app = app(&pool);
    let id = Uuid::new_v4();
    assert_eq!(deliver(&app, id, BODY, "push").await, StatusCode::ACCEPTED);
    assert_eq!(
        deliver(&app, id, BODY, "repository").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(wake(&pool, repo).await, 1);
    assert_eq!(receipts(&pool).await, 1);
    let text: String = sqlx::query_scalar(
        "SELECT to_jsonb(d)::text FROM github_webhook_deliveries d WHERE delivery_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!text.contains("private synthetic body"));
    assert!(!text.contains("untrusted payload SHA"));
    assert!(sqlx::query_scalar::<_,bool>("SELECT bool_and(actor_id IS NULL AND operation_id IS NULL) FROM audit_events WHERE action='GITHUB_WEBHOOK_ACCEPTED'").fetch_one(&pool).await.unwrap());
    assert_eq!(
        deliver(&app, id, &BODY.replace("42", "43"), "push").await,
        StatusCode::CONFLICT
    );
    assert_eq!(wake(&pool, repo).await, 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn concurrent_redeliveries_share_one_receipt_target_audit_and_wake(pool: PgPool) {
    let (_, repo) = repository(&pool, "42", "7").await;
    let app = app(&pool);
    let id = Uuid::new_v4();
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let app = app.clone();
        tasks.push(tokio::spawn(async move {
            deliver(&app, id, BODY, "push").await
        }));
    }
    // Two validation slots deliberately provide backpressure. Retry busy calls
    // with the same delivery identity; no extra durable work may be admitted.
    for task in tasks {
        let status = task.await.unwrap();
        assert!(matches!(
            status,
            StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
        ));
    }
    assert_eq!(deliver(&app, id, BODY, "push").await, StatusCode::ACCEPTED);
    assert_eq!(wake(&pool, repo).await, 1);
    assert_eq!(receipts(&pool).await, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM github_webhook_targets")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE action='GITHUB_WEBHOOK_ACCEPTED'"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        1
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn unknown_connections_and_unsubscribed_events_are_inert_and_replays_cannot_rebind_targets(
    pool: PgPool,
) {
    let (_, repo) = repository(&pool, "+00042", "0007").await;
    let app = app(&pool);
    let id = Uuid::new_v4();
    assert_eq!(
        deliver(&app, id, &BODY.replace("42", "43"), "push").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        deliver(&app, id, BODY, "issues").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(receipts(&pool).await, 0);
    assert_eq!(deliver(&app, id, BODY, "push").await, StatusCode::ACCEPTED);
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=$1")
        .bind(repo)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(deliver(&app, id, BODY, "push").await, StatusCode::ACCEPTED);
    assert_eq!(
        deliver(&app, Uuid::new_v4(), BODY, "push").await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(wake(&pool, repo).await, 1);
    assert_eq!(receipts(&pool).await, 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn a_shared_registered_connection_wakes_each_server_owned_organization_scope(pool: PgPool) {
    let (a, ra) = repository(&pool, "42", "7").await;
    let (b, rb) = repository(&pool, "42", "7").await;
    let app = app(&pool);
    assert_eq!(
        deliver(&app, Uuid::new_v4(), BODY, "push").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(wake(&pool, ra).await, 1);
    assert_eq!(wake(&pool, rb).await, 1);
    assert_eq!(receipts(&pool).await, 1);
    let organizations: Vec<Uuid> = sqlx::query_scalar(
        "SELECT organization_id FROM github_webhook_targets ORDER BY organization_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![a, b];
    expected.sort();
    assert_eq!(organizations, expected);
}
#[sqlx::test(migrations = "../../migrations")]
async fn audit_failure_rolls_back_receipt_wake_and_event_and_the_same_delivery_can_retry(
    pool: PgPool,
) {
    let (_, repo) = repository(&pool, "42", "7").await;
    let app = app(&pool);
    let id = Uuid::new_v4();
    sqlx::raw_sql("CREATE FUNCTION reject_hook_audit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='GITHUB_WEBHOOK_ACCEPTED' THEN RAISE EXCEPTION 'synthetic webhook audit failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER reject_hook_audit BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION reject_hook_audit();").execute(&pool).await.unwrap();
    assert_eq!(
        deliver(&app, id, BODY, "push").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(wake(&pool, repo).await, 0);
    assert_eq!(receipts(&pool).await, 0);
    sqlx::raw_sql("DROP TRIGGER reject_hook_audit ON audit_events")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(deliver(&app, id, BODY, "push").await, StatusCode::ACCEPTED);
    assert!(
        sqlx::query("UPDATE github_webhook_deliveries SET event_type='delete'")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM github_webhook_targets")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE repositories SET ref_wake_version=0 WHERE id=$1")
            .bind(repo)
            .execute(&pool)
            .await
            .is_err()
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn a_receipt_without_complete_scoped_targets_cannot_commit(pool: PgPool) {
    let (_, repo) = repository(&pool, "42", "7").await;
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO github_webhook_deliveries(delivery_id,remote_id,installation_id,payload_hash,event_type) VALUES($1,42,7,$2,'push')").bind(id).bind("a".repeat(64)).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    assert_eq!(receipts(&pool).await, 0);
    assert_eq!(wake(&pool, repo).await, 0);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO github_webhook_deliveries(delivery_id,remote_id,installation_id,payload_hash,event_type) VALUES($1,42,7,$2,'push')").bind(id).bind("a".repeat(64)).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO github_webhook_targets(delivery_id,organization_id,repository_id,configuration_version,audit_id,event_id) SELECT $1,organization_id,id,ref_configuration_version,$3,$4 FROM repositories WHERE id=$2")
        .bind(id).bind(repo).bind(Uuid::new_v4()).bind(Uuid::new_v4()).execute(&mut *tx).await.unwrap();
    assert!(tx.commit().await.is_err());
    assert_eq!(receipts(&pool).await, 0);
    assert_eq!(wake(&pool, repo).await, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn new_delivery_quota_does_not_charge_exact_replays_or_create_partial_wakes(pool: PgPool) {
    let (_, repo) = repository(&pool, "42", "7").await;
    let app = app(&pool);
    let first = Uuid::new_v4();
    assert_eq!(
        deliver(&app, first, BODY, "push").await,
        StatusCode::ACCEPTED
    );
    for _ in 1..600 {
        assert_eq!(
            deliver(&app, Uuid::new_v4(), BODY, "push").await,
            StatusCode::ACCEPTED
        );
    }
    assert_eq!(
        deliver(&app, Uuid::new_v4(), BODY, "push").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        deliver(&app, first, BODY, "push").await,
        StatusCode::ACCEPTED
    );
    assert_eq!(wake(&pool, repo).await, 600);
    assert_eq!(receipts(&pool).await, 600);
}
