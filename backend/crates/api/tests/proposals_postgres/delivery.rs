use super::*;

async fn reviewer(pool: &PgPool, organization: Uuid, domain: &str) -> User {
    let (actor, repository, team) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'fixture',$1::text,'Delivery reviewer')")
        .bind(actor).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role,review_domains) VALUES($1,$2,'REVIEWER',$3)")
        .bind(organization).bind(actor).bind(vec![domain]).execute(pool).await.unwrap();
    let credentials = SessionStore::new(pool.clone())
        .mint(actor, 3600)
        .await
        .unwrap();
    User {
        actor,
        repository,
        development_repository: Uuid::nil(),
        team,
        token: credentials.session_cookie_value().into(),
        csrf: credentials.csrf_cookie_value().into(),
    }
}

async fn transition(
    app: &Router,
    reviewer: &User,
    proposal: Uuid,
    request_id: Uuid,
    expected_version: i64,
    status: &str,
    evidence_reference: Option<&str>,
    planned_explicit: bool,
) -> (StatusCode, serde_json::Value) {
    let body = serde_json::json!({
        "request_id": request_id,
        "expected_version": expected_version,
        "status": status,
        "evidence_reference": evidence_reference,
        "planned_explicit": planned_explicit,
    });
    json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/proposals/{proposal}/delivery"))
                    .header("Cookie", format!("specspace-session={}", reviewer.token))
                    .header("X-Expected-Actor", reviewer.actor.to_string())
                    .header("Origin", ORIGIN)
                    .header("X-XSRF-TOKEN", &reviewer.csrf)
                    .header("Content-Type", "application/json")
                    .body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await
}

#[sqlx::test(migrations = "../../migrations")]
async fn delivery_transitions_are_domain_gated_durable_and_idempotent(pool: PgPool) {
    let mut author = user(&pool, "CONTRIBUTOR").await;
    let development_repository = Uuid::new_v4();
    let organization: Uuid =
        sqlx::query_scalar("SELECT organization_id FROM repositories WHERE id=$1")
            .bind(author.repository)
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO development_repositories(id,organization_id,provider,remote_id,installation_id,github_full_name) VALUES($1,$2,'GITHUB','43','7','example/service')")
        .bind(development_repository).bind(organization).execute(&pool).await.unwrap();
    author.development_repository = development_repository;
    let (app, provider, worker) = app(&pool, &author);
    let (_, options) = get(&app, &author, "/api/v1/proposals/options").await;
    assert_eq!(options["repositories"].as_array().unwrap().len(), 1);
    assert_eq!(
        options["repositories"][0]["repository_id"],
        author.repository.to_string()
    );
    let (status, ticket) = create(&app, &author, &input(&author), "delivery-create").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ticket}");
    worker.run_once().await.unwrap();
    let proposal = Uuid::parse_str(ticket["proposal_id"].as_str().unwrap()).unwrap();
    let development = reviewer(&pool, organization, "DEVELOPMENT").await;
    let product = reviewer(&pool, organization, "PRODUCT").await;
    provider.main.store(1, Ordering::SeqCst);

    let unreachable = transition(
        &app,
        &development,
        proposal,
        Uuid::new_v4(),
        1,
        "IMPLEMENTED",
        Some("https://github.com/example/service/pull/42"),
        false,
    )
    .await;
    assert_eq!(unreachable.0, StatusCode::CONFLICT, "{}", unreachable.1);
    assert_eq!(unreachable.1["error"]["code"], "DELIVERY_STATUS_STALE");
    provider.delivery_merged.store(true, Ordering::SeqCst);
    let merged_unreachable = transition(
        &app,
        &development,
        proposal,
        Uuid::new_v4(),
        1,
        "IMPLEMENTED",
        Some("https://github.com/example/service/pull/42"),
        false,
    )
    .await;
    assert_eq!(
        merged_unreachable.0,
        StatusCode::CONFLICT,
        "{}",
        merged_unreachable.1
    );
    provider
        .delivery_merge_reachable
        .store(true, Ordering::SeqCst);

    let planned = transition(
        &app,
        &product,
        proposal,
        Uuid::new_v4(),
        2,
        "PLANNED",
        None,
        true,
    )
    .await;
    assert_eq!(planned.0, StatusCode::OK, "{}", planned.1);
    assert_eq!(planned.1["version"], 2);
    assert_eq!(planned.1["changed"], false);

    let foreign_repository_link = transition(
        &app,
        &development,
        proposal,
        Uuid::new_v4(),
        2,
        "IMPLEMENTED",
        Some("https://github.com/attacker/other-repository/pull/42"),
        false,
    )
    .await;
    assert_eq!(foreign_repository_link.0, StatusCode::CONFLICT);
    assert_eq!(
        foreign_repository_link.1["error"]["code"],
        "DELIVERY_STATUS_STALE"
    );

    let implemented_request = Uuid::new_v4();
    let implemented = transition(
        &app,
        &development,
        proposal,
        implemented_request,
        2,
        "IMPLEMENTED",
        Some("https://github.com/example/service/pull/42"),
        false,
    )
    .await;
    assert_eq!(implemented.0, StatusCode::OK, "{}", implemented.1);
    assert_eq!(implemented.1["status"], "IMPLEMENTED");
    assert_eq!(implemented.1["version"], 3);

    let replay = transition(
        &app,
        &development,
        proposal,
        implemented_request,
        2,
        "IMPLEMENTED",
        Some("https://github.com/example/service/pull/42"),
        false,
    )
    .await;
    assert_eq!(replay.0, StatusCode::OK, "{}", replay.1);
    assert_eq!(replay.1["replayed"], true);

    let release_request = Uuid::new_v4();
    let forbidden_release = transition(
        &app,
        &development,
        proposal,
        release_request,
        3,
        "RELEASED",
        Some("https://releases.example.test/1.2.3"),
        false,
    )
    .await;
    assert_eq!(forbidden_release.0, StatusCode::FORBIDDEN);

    let released = transition(
        &app,
        &product,
        proposal,
        release_request,
        3,
        "RELEASED",
        Some("https://releases.example.test/1.2.3"),
        false,
    )
    .await;
    assert_eq!(released.0, StatusCode::OK, "{}", released.1);
    assert_eq!(released.1["status"], "RELEASED");
    assert_eq!(released.1["version"], 4);

    let downgrade = transition(
        &app,
        &product,
        proposal,
        Uuid::new_v4(),
        4,
        "PLANNED",
        None,
        true,
    )
    .await;
    assert_eq!(downgrade.0, StatusCode::CONFLICT);
    let (status, version, active_snapshot): (String, i64, Option<Uuid>) = sqlx::query_as(
        "SELECT delivery_status,version,active_review_snapshot_id FROM proposals WHERE id=$1",
    )
    .bind(proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((status, version), ("RELEASED".into(), 4));
    assert!(active_snapshot.is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM proposal_delivery_actions WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        3
    );
}
