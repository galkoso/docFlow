use super::*;

async fn action(
    app: &Router,
    user: &User,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("Cookie", format!("specspace-session={}", user.token))
                    .header("X-Expected-Actor", user.actor.to_string())
                    .header("Origin", ORIGIN)
                    .header("X-XSRF-TOKEN", &user.csrf)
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
async fn close_and_reopen_keep_the_branch_and_require_its_exact_current_head(pool: PgPool) {
    let maintainer = user(&pool, "MAINTAINER").await;
    let (app, provider, worker) = app(&pool, &maintainer);
    let (status, ticket) = create(&app, &maintainer, &input(&maintainer), "lifecycle-create").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ticket}");
    worker.run_once().await.unwrap();
    let proposal = Uuid::parse_str(ticket["proposal_id"].as_str().unwrap()).unwrap();
    let before: (String, i64, String, i64) = sqlx::query_as(
        "SELECT p.state,p.version,p.head_sha,(SELECT count(*) FROM git_operations o WHERE o.proposal_id=p.id AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND o.state IN ('PENDING','RUNNING','UNKNOWN')) FROM proposals p WHERE p.id=$1",
    ).bind(proposal).fetch_one(&pool).await.unwrap();
    assert_eq!(before, ("DRAFT".into(), 2, OLD.into(), 0));
    let close = action(
        &app,
        &maintainer,
        &format!("/api/v1/proposals/{proposal}/close"),
        serde_json::json!({"expected_version":2,"reason":"הצורך בוטל לאחר תיאום"}),
    )
    .await;
    assert_eq!(close.0, StatusCode::OK, "{}", close.1);
    assert_eq!(close.1["state"], "CLOSED");
    assert_eq!(close.1["version"], 3);
    assert_eq!(close.1["head_sha"], OLD);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT result FROM audit_events WHERE entity_id=$1 AND action='PROPOSAL_CLOSED'"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        "הצורך בוטל לאחר תיאום"
    );
    let branch = BranchName::parse("change/25-new-proposal").unwrap();
    assert_eq!(provider.branch_head(&branch).await.unwrap().as_str(), OLD);

    provider.refs.lock().unwrap().remove(branch.as_str());
    let missing = action(
        &app,
        &maintainer,
        &format!("/api/v1/proposals/{proposal}/reopen"),
        serde_json::json!({"expected_version":3,"expected_head_sha":OLD}),
    )
    .await;
    assert_eq!(missing.0, StatusCode::CONFLICT, "{}", missing.1);
    assert_eq!(missing.1["error"]["code"], "PROPOSAL_CONTEXT_CHANGED");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM proposals WHERE id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "CLOSED"
    );

    provider
        .refs
        .lock()
        .unwrap()
        .insert(branch.as_str().into(), CommitSha::parse(OLD).unwrap());
    let reopened = action(
        &app,
        &maintainer,
        &format!("/api/v1/proposals/{proposal}/reopen"),
        serde_json::json!({"expected_version":3,"expected_head_sha":OLD}),
    )
    .await;
    assert_eq!(reopened.0, StatusCode::OK, "{}", reopened.1);
    assert_eq!(reopened.1["state"], "DRAFT");
    assert_eq!(reopened.1["version"], 4);
    assert_eq!(reopened.1["head_sha"], OLD);
    let state: (String, Option<Uuid>) =
        sqlx::query_as("SELECT state,active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(state.0, "DRAFT");
    assert!(state.1.is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM proposal_lifecycle_actions WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        2
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn contributor_cannot_close_proposal(pool: PgPool) {
    let contributor = user(&pool, "CONTRIBUTOR").await;
    let (app, _, worker) = app(&pool, &contributor);
    let (status, ticket) = create(
        &app,
        &contributor,
        &input(&contributor),
        "lifecycle-contributor",
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ticket}");
    worker.run_once().await.unwrap();
    let proposal = ticket["proposal_id"].as_str().unwrap();
    let response = action(
        &app,
        &contributor,
        &format!("/api/v1/proposals/{proposal}/close"),
        serde_json::json!({"expected_version":1,"reason":"סגירה"}),
    )
    .await;
    assert_eq!(response.0, StatusCode::FORBIDDEN, "{}", response.1);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM proposals WHERE id=$1")
            .bind(Uuid::parse_str(proposal).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap(),
        "DRAFT"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn merged_proposal_cannot_be_reopened(pool: PgPool) {
    let maintainer = user(&pool, "MAINTAINER").await;
    let (app, _, worker) = app(&pool, &maintainer);
    let (status, ticket) = create(&app, &maintainer, &input(&maintainer), "merged-reopen").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{ticket}");
    worker.run_once().await.unwrap();
    let proposal = Uuid::parse_str(ticket["proposal_id"].as_str().unwrap()).unwrap();
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='MERGED' WHERE id=$1")
        .bind(proposal)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&pool)
        .await
        .unwrap();

    let response = action(
        &app,
        &maintainer,
        &format!("/api/v1/proposals/{proposal}/reopen"),
        serde_json::json!({"expected_version":2,"expected_head_sha":OLD}),
    )
    .await;
    assert_eq!(response.0, StatusCode::CONFLICT, "{}", response.1);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM proposals WHERE id=$1")
            .bind(proposal)
            .fetch_one(&pool)
            .await
            .unwrap(),
        "MERGED"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM proposal_lifecycle_actions WHERE proposal_id=$1"
        )
        .bind(proposal)
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
}
