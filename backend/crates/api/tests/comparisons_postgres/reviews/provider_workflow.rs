use super::*;
use specspace_application::{
    pr_lifecycle::PrLifecycleProviderFactory,
    pr_sync::{PrProviderError, PrSiteOrigin},
};
use specspace_git_adapter::pull_requests::{
    PullRequest, PullRequestError, PullRequestLifecycle, PullRequestLifecycleProvider,
    PullRequestNumber, PullRequestScope, PullRequestState,
};
use specspace_infrastructure::{
    pr_lifecycle::{PrLifecycleObserver, ProviderWorkflowDispatcher},
    pr_sync::PgPrSync,
};

struct Lifecycle;
#[async_trait]
impl PrLifecycleProviderFactory for Lifecycle {
    async fn pr_lifecycle_provider_bound(
        &self,
        b: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestLifecycleProvider>, PrProviderError> {
        assert_eq!((b.remote_id, b.installation_id), (42, 7));
        Ok(Arc::new(Self))
    }
}
#[async_trait]
impl PullRequestLifecycleProvider for Lifecycle {
    async fn pull_request_lifecycle(
        &self,
        s: &PullRequestScope,
        n: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError> {
        Ok(PullRequestLifecycle {
            id: 77,
            node_id: "SYNTHETIC_PR_9".into(),
            number: n,
            repository_id: 42,
            branch: s.branch().clone(),
            head: sha(HEAD),
            target: sha(MAIN),
            state: PullRequestState::Closed,
            draft: true,
            url: "https://github.com/synthetic/specs/pull/9".into(),
            closed_at: Some("2026-12-02T00:00:00Z".parse().unwrap()),
            merged_at: None,
            merge_commit: None,
        })
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn authorized_detail_exposes_historical_system_provenance_and_preserves_tenant_scope(
    pool: PgPool,
) {
    let (f, _, _) = configured(&pool, false).await;
    publish(&f, 2).await;
    let event: Uuid = sqlx::query_scalar(
        "SELECT id FROM outbox WHERE entity_id=$1 AND event_type='REVIEW_SNAPSHOT_PUBLISHED'",
    )
    .bind(f.proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    let store = PgPrSync::new(pool.clone());
    store
        .reserve(
            f.owner.id,
            f.proposal,
            event,
            &PrSiteOrigin::parse("https://specs.example", false).unwrap(),
        )
        .await
        .unwrap();
    let lease = store.claim(Uuid::new_v4(), 60).await.unwrap().unwrap();
    let source = lease.intent().source();
    let pr = PullRequest {
        id: 77,
        node_id: "SYNTHETIC_PR_9".into(),
        number: PullRequestNumber::new(9).unwrap(),
        repository_id: 42,
        branch: source.branch.clone(),
        head: source.head.clone(),
        target: source.target.clone(),
        state: PullRequestState::Open,
        draft: true,
        mergeable: None,
        title: lease.intent().content().title().into(),
        body: lease.intent().content().body().into(),
        url: "https://github.com/synthetic/specs/pull/9".into(),
    };
    store.start_write(&lease, &[]).await.unwrap();
    store.complete(&lease, &pr).await.unwrap();
    let path = format!("/api/v1/proposals/{}", f.proposal);
    let initial = get(&f.app, &f.owner, &path, true).await;
    assert_eq!(initial.0, StatusCode::OK);
    assert!(initial.1.get("provider_workflow").is_none());
    let repository: Uuid = sqlx::query_scalar("SELECT repository_id FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    PrLifecycleObserver::new(
        pool.clone(),
        Arc::new(Lifecycle),
        Arc::new(Factory {
            provider: f.provider.clone(),
            repository,
        }),
    )
    .run_once()
    .await
    .unwrap();
    ProviderWorkflowDispatcher::new(pool.clone())
        .run_once()
        .await
        .unwrap();
    let detail = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(detail.0, StatusCode::OK, "{}", detail.1);
    assert_eq!(detail.1["state"], "CLOSED");
    assert_eq!(detail.1["provider_workflow"]["blocked"], true);
    let proof = &detail.1["provider_workflow"]["last_transition"];
    assert_eq!(proof["kind"], "CLOSED");
    assert_eq!(proof["pr_number"], "9");
    assert_eq!(proof["url"], "https://github.com/synthetic/specs/pull/9");
    assert_eq!(proof["head_sha"], HEAD);
    assert!(proof["merge_commit_sha"].is_null());
    assert_eq!(detail.1["capabilities"]["can_reopen"], false);
    assert!(!detail.1.to_string().contains("PRIVATE SOURCE SENTINEL"));
    let foreign = fixture(&pool, true).await;
    assert_eq!(
        get(&f.app, &foreign.owner, &path, true).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("DELETE FROM memberships WHERE organization_id=$1 AND user_id=$2")
        .bind(f.organization)
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(&f.app, &f.actor, &path, true).await.0,
        StatusCode::UNAUTHORIZED
    );
}
