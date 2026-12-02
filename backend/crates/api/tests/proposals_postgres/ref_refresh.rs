use super::*;
async fn refresh(
    app: &Router,
    user: &User,
    uri: &str,
    method: &str,
    body: &str,
    expected: Uuid,
    csrf: bool,
) -> axum::response::Response {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("Cookie", format!("specspace-session={}", user.token))
        .header("X-Expected-Actor", expected.to_string())
        .header("Content-Type", "application/json")
        .header("Idempotency-Key", "synthetic-refresh");
    if csrf {
        request = request
            .header("Origin", ORIGIN)
            .header("X-XSRF-TOKEN", &user.csrf);
    }
    app.clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn explicit_refresh_is_actor_bound_idempotent_and_never_reads_provider_on_admission_or_status(
    pool: PgPool,
) {
    let actor = user(&pool, "CONTRIBUTOR").await;
    let reader = colleague(&pool, &actor, "READER").await;
    let (app, provider, worker) = app(&pool, &actor);
    let (_, ticket) = create(&app, &actor, &input(&actor), "refresh-create").await;
    assert!(matches!(
        worker.run_once().await.unwrap(),
        ProvisionWork::Completed(_)
    ));
    let uri = format!(
        "/api/v1/proposals/{}/ref-refresh",
        ticket["proposal_id"].as_str().unwrap()
    );
    let reads = provider.reads.load(Ordering::SeqCst);
    let writes = provider.writes.load(Ordering::SeqCst);
    let response = refresh(&app, &reader, &uri, "POST", "{}", reader.actor, true).await;
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    let (code, accepted) = json(response).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(accepted["state"], "ACCEPTED");
    let (code, replayed) =
        json(refresh(&app, &reader, &uri, "POST", "{}", reader.actor, true).await).await;
    assert_eq!(code, StatusCode::ACCEPTED);
    assert_eq!(accepted, replayed);
    let (code, status) =
        json(refresh(&app, &reader, &location, "GET", "", reader.actor, false).await).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(status["state"], "QUEUED");
    assert_eq!(status["request_id"], accepted["request_id"]);
    let (code, _) =
        json(refresh(&app, &actor, &location, "GET", "", actor.actor, false).await).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    assert_eq!(provider.reads.load(Ordering::SeqCst), reads);
    assert_eq!(provider.writes.load(Ordering::SeqCst), writes);
}
#[sqlx::test(migrations = "../../migrations")]
async fn refresh_rejects_missing_csrf_identity_changes_untrusted_fields_and_query_parameters(
    pool: PgPool,
) {
    let actor = user(&pool, "CONTRIBUTOR").await;
    let (app, _, _) = app(&pool, &actor);
    let uri = format!("/api/v1/proposals/{}/ref-refresh", Uuid::new_v4());
    for (expected, csrf, body, suffix, code) in [
        (actor.actor, false, "{}", "", StatusCode::FORBIDDEN),
        (Uuid::new_v4(), true, "{}", "", StatusCode::CONFLICT),
        (
            actor.actor,
            true,
            "{\"head_sha\":\"untrusted\"}",
            "",
            StatusCode::BAD_REQUEST,
        ),
        (
            actor.actor,
            true,
            "{}",
            "?force=true",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            refresh(
                &app,
                &actor,
                &format!("{uri}{suffix}"),
                "POST",
                body,
                expected,
                csrf
            )
            .await
            .status(),
            code
        );
    }
    assert_eq!(
        refresh(
            &app,
            &actor,
            &uri,
            "POST",
            &" ".repeat(2048),
            actor.actor,
            true
        )
        .await
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM proposal_ref_refresh")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn refresh_receipts_disappear_from_http_scope_after_membership_revocation(pool: PgPool) {
    let actor = user(&pool, "CONTRIBUTOR").await;
    let reader = colleague(&pool, &actor, "READER").await;
    let (app, _, worker) = app(&pool, &actor);
    let (_, ticket) = create(&app, &actor, &input(&actor), "refresh-revoke").await;
    worker.run_once().await.unwrap();
    let uri = format!(
        "/api/v1/proposals/{}/ref-refresh",
        ticket["proposal_id"].as_str().unwrap()
    );
    let response = refresh(&app, &reader, &uri, "POST", "{}", reader.actor, true).await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    sqlx::query("DELETE FROM memberships WHERE user_id=$1")
        .bind(reader.actor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        refresh(&app, &reader, &location, "GET", "", reader.actor, false)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        refresh(&app, &reader, &uri, "POST", "{}", reader.actor, true)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
}
