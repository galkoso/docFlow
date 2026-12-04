use super::*;
use specspace_infrastructure::base_updates::BaseUpdateWork;

#[sqlx::test(migrations = "../../migrations")]
async fn maintainer_base_update_is_durable_and_publishes_job_result(pool: PgPool) {
    let user = user(&pool, "MAINTAINER").await;
    let (app, provider, provisioner) = app(&pool, &user);
    let (status, ticket) = create(&app, &user, &input(&user), "base-provision").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    provisioner.run_once().await.unwrap();
    let proposal = ticket["proposal_id"].as_str().unwrap();
    provider.main.store(1, Ordering::SeqCst);
    sqlx::query("ALTER TABLE proposals DISABLE TRIGGER merge_proposal_state")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET target_sha=$2,version=version+1 WHERE id=$1")
        .bind(Uuid::parse_str(proposal).unwrap())
        .bind(NEW)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE proposals SET state='APPROVED' WHERE id=$1")
        .bind(Uuid::parse_str(proposal).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE proposals ENABLE TRIGGER merge_proposal_state")
        .execute(&pool)
        .await
        .unwrap();
    let mut worker_state = AppState::new(pool.clone());
    worker_state.configure_comparison_source(Arc::new(Source {
        repository: user.repository,
        development_repository: user.development_repository,
        pool: pool.clone(),
        provider: provider.clone(),
    }));
    let worker = worker_state
        .base_update_worker(std::time::Duration::from_secs(30))
        .unwrap();
    let body = serde_json::json!({"expected_head_sha":OLD,"expected_target_sha":NEW});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/refresh-base"))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .header("Origin", ORIGIN)
                .header("X-XSRF-TOKEN", &user.csrf)
                .header("Idempotency-Key", "refresh-main")
                .header("Content-Type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    let (_, accepted) = json(response).await;
    assert_eq!(accepted["proposal_id"], proposal);
    assert_eq!(
        worker.run_once().await.unwrap(),
        BaseUpdateWork::Completed(
            Uuid::parse_str(accepted["job_id"].as_str().unwrap()).unwrap(),
            "UPDATED".into()
        )
    );
    let (_, job) = get(&app, &user, &location).await;
    assert_eq!(job["state"], "SUCCEEDED");
    assert_eq!(job["phase"], "UPDATED");
    assert_eq!(job["base_update"]["disposition"], "UPDATED");
    assert_eq!(job["base_update"]["new_head_sha"], MERGED);
    assert_eq!(job["base_update"]["observed_main_sha"], NEW);
    let (head, base, target, state, active_snapshot): (String,String,String,String,Option<Uuid>) =
        sqlx::query_as("SELECT head_sha,base_sha,target_sha,state,active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(Uuid::parse_str(proposal).unwrap()).fetch_one(&pool).await.unwrap();
    assert_eq!(head, MERGED);
    assert_eq!(base, NEW);
    assert_eq!(target, NEW);
    assert_eq!(state, "IN_REVIEW");
    assert!(active_snapshot.is_none());
    let write_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM proposal_base_update_writes WHERE operation_id=$1",
    )
    .bind(Uuid::parse_str(accepted["operation_id"].as_str().unwrap()).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(write_count, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn contributor_cannot_reserve_base_update_or_trigger_provider_reads(pool: PgPool) {
    let user = user(&pool, "CONTRIBUTOR").await;
    let (app, provider, provisioner) = app(&pool, &user);
    let (status, ticket) = create(&app, &user, &input(&user), "contributor-provision").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    provisioner.run_once().await.unwrap();
    let proposal = ticket["proposal_id"].as_str().unwrap();
    provider.main.store(1, Ordering::SeqCst);
    sqlx::query("UPDATE proposals SET target_sha=$2,version=version+1 WHERE id=$1")
        .bind(Uuid::parse_str(proposal).unwrap())
        .bind(NEW)
        .execute(&pool)
        .await
        .unwrap();
    let reads = provider.reads.load(Ordering::SeqCst);
    let body = serde_json::json!({"expected_head_sha":OLD,"expected_target_sha":NEW});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/refresh-base"))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .header("Origin", ORIGIN)
                .header("X-XSRF-TOKEN", &user.csrf)
                .header("Idempotency-Key", "contributor-update")
                .header("Content-Type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(provider.reads.load(Ordering::SeqCst), reads);
    let operations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM git_operations WHERE proposal_id=$1 AND kind='REFRESH_BASE'",
    )
    .bind(Uuid::parse_str(proposal).unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(operations, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn conflict_receipt_exposes_bounded_base_ours_and_theirs_blob_stages(pool: PgPool) {
    let user = user(&pool, "MAINTAINER").await;
    let (app, provider, provisioner) = app(&pool, &user);
    let (status, ticket) = create(&app, &user, &input(&user), "conflicting-base").await;
    assert_eq!(status, StatusCode::ACCEPTED);
    provisioner.run_once().await.unwrap();
    provider.main.store(1, Ordering::SeqCst);
    provider.merge_conflict.store(true, Ordering::SeqCst);
    let proposal = Uuid::parse_str(ticket["proposal_id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE proposals SET target_sha=$2,version=version+1 WHERE id=$1")
        .bind(proposal)
        .bind(NEW)
        .execute(&pool)
        .await
        .unwrap();
    let mut worker_state = AppState::new(pool.clone());
    worker_state.configure_comparison_source(Arc::new(Source {
        repository: user.repository,
        development_repository: user.development_repository,
        pool: pool.clone(),
        provider,
    }));
    let worker = worker_state
        .base_update_worker(std::time::Duration::from_secs(30))
        .unwrap();
    let body = serde_json::json!({"expected_head_sha":OLD,"expected_target_sha":NEW});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{proposal}/refresh-base"))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .header("Origin", ORIGIN)
                .header("X-XSRF-TOKEN", &user.csrf)
                .header("Idempotency-Key", "conflicting-update")
                .header("Content-Type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let location = response.headers()["location"].to_str().unwrap().to_owned();
    worker.run_once().await.unwrap();
    let (_, job) = get(&app, &user, &location).await;
    assert_eq!(job["base_update"]["disposition"], "CONFLICT");
    assert_eq!(job["base_update"]["conflict_manifest"]["base_sha"], MERGED);
    assert_eq!(job["base_update"]["conflict_manifest"]["ours_sha"], OLD);
    assert_eq!(job["base_update"]["conflict_manifest"]["theirs_sha"], NEW);
    assert_eq!(
        job["base_update"]["conflict_manifest"]["files"][0]["path"],
        "docs/overview.md"
    );
    assert_eq!(
        job["base_update"]["conflict_manifest"]["files"][0]["base_blob_sha"],
        MERGED
    );
    assert_eq!(
        job["base_update"]["conflict_manifest"]["files"][0]["ours_blob_sha"],
        OLD
    );
    assert_eq!(
        job["base_update"]["conflict_manifest"]["files"][0]["theirs_blob_sha"],
        NEW
    );
    let content_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/proposals/{proposal}/conflicts/content?path=docs%2Foverview.md"
                ))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(content_response.status(), StatusCode::OK);
    let (_, content) = json(content_response).await;
    assert_eq!(content["path"], "docs/overview.md");
    assert_eq!(content["base"], "base text\n");
    assert_eq!(content["ours"], "ours text\n");
    assert_eq!(content["theirs"], "theirs text\n");
    let summary_response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/proposals/{proposal}/conflicts"))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(summary_response.status(), StatusCode::OK);
    let (_, summary) = json(summary_response).await;
    assert_eq!(summary["proposal_id"], proposal.to_string());
    assert_eq!(summary["conflict_manifest"]["state"], "CONFLICT");
    sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
        .bind(proposal)
        .bind(MERGED)
        .execute(&pool)
        .await
        .unwrap();
    let stale_summary = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!("/api/v1/proposals/{proposal}/conflicts"))
                .header("Cookie", format!("specspace-session={}", user.token))
                .header("X-Expected-Actor", user.actor.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale_summary.status(), StatusCode::OK);
    let (_, historical) = json(stale_summary).await;
    assert_eq!(historical["conflict_manifest"]["state"], "CONFLICT");
}
