use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::Value;
use specspace_api::{AppState, auth::CookiePolicy, router};
use specspace_application::{
    comparison_reader::RepositoryBinding,
    native_enforcement::{EnforcementProviderError, EnforcementProviderFactory},
};
use specspace_git_adapter::{
    GitError,
    enforcement::{
        EnforcementError, EnforcementScope, NativeEnforcement, NativeEnforcementProvider,
    },
};
use specspace_infrastructure::sessions::SessionStore;
use sqlx::PgPool;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;

struct Actor {
    id: Uuid,
    token: String,
}
struct Fixture {
    actor: Actor,
    repository: Uuid,
}
async fn actor(pool: &PgPool, org: Uuid, role: &str) -> Actor {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'fixture',$1::text,'Synthetic enforcement user')").bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,$3)")
        .bind(org)
        .bind(id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    let credentials = SessionStore::new(pool.clone())
        .mint(id, 3600)
        .await
        .unwrap();
    Actor {
        id,
        token: credentials.session_cookie_value().into(),
    }
}
async fn fixture(pool: &PgPool, role: &str) -> Fixture {
    let organization = Uuid::new_v4();
    let repository = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO organizations(id,name) VALUES($1,'Synthetic enforcement organization')",
    )
    .bind(organization)
    .execute(pool)
    .await
    .unwrap();
    let actor = actor(pool, organization, role).await;
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id,check_app_id) VALUES($1,$2,'GITHUB','42','7',7)").bind(repository).bind(organization).execute(pool).await.unwrap();
    Fixture { actor, repository }
}

#[derive(Clone)]
struct Source {
    calls: Arc<AtomicUsize>,
    app_id: u64,
    revoke: Option<(PgPool, Uuid)>,
    rate_limit: bool,
}
#[async_trait]
impl EnforcementProviderFactory for Source {
    fn configured_app_id(&self) -> Option<u64> {
        Some(self.app_id)
    }

    async fn enforcement_provider_bound(
        &self,
        _: &RepositoryBinding,
    ) -> Result<Arc<dyn NativeEnforcementProvider>, EnforcementProviderError> {
        Ok(Arc::new(Provider {
            calls: self.calls.clone(),
            revoke: self.revoke.clone(),
            rate_limit: self.rate_limit,
        }))
    }
}
struct Provider {
    calls: Arc<AtomicUsize>,
    revoke: Option<(PgPool, Uuid)>,
    rate_limit: bool,
}
#[async_trait]
impl NativeEnforcementProvider for Provider {
    async fn native_enforcement(
        &self,
        scope: &EnforcementScope,
    ) -> Result<NativeEnforcement, EnforcementError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.rate_limit {
            return Err(EnforcementError::Provider(GitError::RateLimited {
                retry_after_seconds: Some(45),
            }));
        }
        if call == 0
            && let Some((pool, actor)) = &self.revoke
        {
            sqlx::query("UPDATE memberships SET role='CONTRIBUTOR' WHERE user_id=$1")
                .bind(actor)
                .execute(pool)
                .await
                .unwrap();
        }
        Ok(NativeEnforcement {
            scope: scope.clone(),
            squash_enabled: true,
            rulesets: vec![],
            classic: None,
        })
    }
}
fn app(pool: &PgPool, calls: Arc<AtomicUsize>) -> Router {
    app_with(
        pool,
        Arc::new(Source {
            calls,
            app_id: 7,
            revoke: None,
            rate_limit: false,
        }),
    )
}
fn app_with(pool: &PgPool, source: Arc<Source>) -> Router {
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    state.configure_enforcement_source(source);
    router(state)
}
async fn request(
    app: &Router,
    actor: &Actor,
    uri: String,
    bind_actor: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .uri(uri)
        .header("Cookie", format!("specspace-session={}", actor.token));
    if bind_actor {
        builder = builder.header("X-Expected-Actor", actor.id.to_string());
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_gets_two_sample_read_only_report_and_request_scope_is_strict(pool: PgPool) {
    let f = fixture(&pool, "ADMIN").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let app = app(&pool, calls.clone());
    let path = format!("/api/v1/admin/repositories/{}/enforcement", f.repository);
    let (status, report) = request(&app, &f.actor, path.clone(), true).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(report["fully_enforced"], false);
    assert_eq!(report["squash_enabled"], true);
    assert_eq!(report["assessment"]["app_bound_policy_check"], false);
    let (status, _) = request(&app, &f.actor, format!("{path}?scope=other"), true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = request(&app, &f.actor, path, false).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn non_admin_and_foreign_repository_are_rejected_before_provider_access(pool: PgPool) {
    let f = fixture(&pool, "CONTRIBUTOR").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let app = app(&pool, calls.clone());
    let path = format!("/api/v1/admin/repositories/{}/enforcement", f.repository);
    let (status, _) = request(&app, &f.actor, path, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let other = Uuid::new_v4();
    let (status, _) = request(
        &app,
        &f.actor,
        format!("/api/v1/admin/repositories/{other}/enforcement"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn admin_revocation_during_provider_io_invalidates_the_report(pool: PgPool) {
    let f = fixture(&pool, "ADMIN").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(Source {
        calls: calls.clone(),
        app_id: 7,
        revoke: Some((pool.clone(), f.actor.id)),
        rate_limit: false,
    });
    let app = app_with(&pool, source);
    let path = format!("/api/v1/admin/repositories/{}/enforcement", f.repository);
    let (status, _) = request(&app, &f.actor, path, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_rate_limit_is_shared_and_blocks_further_provider_io(pool: PgPool) {
    let f = fixture(&pool, "ADMIN").await;
    let calls = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(Source {
        calls: calls.clone(),
        app_id: 7,
        revoke: None,
        rate_limit: true,
    });
    let app = app_with(&pool, source);
    let path = format!("/api/v1/admin/repositories/{}/enforcement", f.repository);
    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&path)
                .header("Cookie", format!("specspace-session={}", f.actor.token))
                .header("X-Expected-Actor", f.actor.id.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers().get("Retry-After").unwrap(), "45");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (status, _) = request(&app, &f.actor, path, true).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
