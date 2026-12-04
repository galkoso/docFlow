use crate::{AppState, ErrorBody, auth, proposals, review_configuration::NoQuery};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use specspace_application::{
    comparison_reader::RepositoryBinding,
    native_enforcement::{NativeProtectionAssessment, assess},
};
use specspace_git_adapter::{
    GitError,
    enforcement::{EnforcementError, EnforcementScope, NativeEnforcement},
};
use sqlx::FromRow;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(FromRow, Clone, PartialEq, Eq)]
struct Context {
    organization: Uuid,
    remote_id: String,
    installation_id: String,
    check_app_id: Option<i64>,
    repository_version: i64,
    role: String,
    member_version: i64,
    user_version: i64,
    provider: String,
    default_branch: String,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
struct EnforcementReport {
    repository_id: Uuid,
    repository_version: i64,
    app_id: String,
    checked_at_unix: u64,
    fully_enforced: bool,
    squash_enabled: bool,
    hidden_bypass_lists: bool,
    assessment: NativeProtectionAssessment,
}

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/repositories/{repository}/enforcement",
        get(read),
    )
}

#[utoipa::path(get,path="/api/v1/admin/repositories/{repository}/enforcement",operation_id="readNativeEnforcement",security(("sessionCookie"=[])),
    params(("repository"=Uuid,Path),("X-Expected-Actor"=Uuid,Header)),
    responses((status=200,body=EnforcementReport,description="Two matching, bounded read-only native policy observations; this report is not approval or merge authority."),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=429,body=ErrorBody,headers(("Retry-After"=u64))),(status=503,body=ErrorBody)))]
async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    query: Result<Query<NoQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(identity) => {
            if let Err(error) = auth::verify_actor(&headers, &identity) {
                return error.into_response();
            }
            identity.user_id
        }
        Err(error) => return error.into_response(),
    };
    let (Ok(Path(repository)), Ok(_)) = (path, query) else {
        return proposals::invalid_query();
    };
    let before = match resolve(&state, actor, repository).await {
        Ok(Some(context)) => context,
        Ok(None) => return problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
        Err(ResolveError::Forbidden) => return problem(StatusCode::FORBIDDEN, "ADMIN_REQUIRED"),
        Err(ResolveError::Unavailable) => {
            return problem(StatusCode::SERVICE_UNAVAILABLE, "ENFORCEMENT_UNAVAILABLE");
        }
    };
    if before.provider != "GITHUB"
        || before.default_branch != "main"
        || before.repository_version < 0
    {
        return problem(StatusCode::CONFLICT, "REPOSITORY_CONFIGURATION_CHANGED");
    }
    let (Ok(remote_id), Ok(installation_id), Some(app_id)) = (
        before.remote_id.parse::<u64>(),
        before.installation_id.parse::<u64>(),
        before.check_app_id.and_then(|id| u64::try_from(id).ok()),
    ) else {
        return problem(StatusCode::CONFLICT, "ENFORCEMENT_NOT_CONFIGURED");
    };
    if remote_id == 0 || installation_id == 0 || app_id == 0 {
        return problem(StatusCode::CONFLICT, "ENFORCEMENT_NOT_CONFIGURED");
    }
    if state.enforcement_source.configured_app_id() != Some(app_id) {
        return problem(StatusCode::CONFLICT, "ENFORCEMENT_APP_ID_MISMATCH");
    }
    match specspace_infrastructure::native_enforcement_backoff::remaining(
        &state.database,
        before.organization,
        repository,
        &before.remote_id,
        &before.installation_id,
    )
    .await
    {
        Ok(Some(seconds)) => return rate_limited(seconds),
        Ok(None) => {}
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "ENFORCEMENT_UNAVAILABLE"),
    }
    let permit = match state.enforcement_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            let mut response = problem(StatusCode::TOO_MANY_REQUESTS, "ENFORCEMENT_BUSY");
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
            return response;
        }
    };
    let binding = RepositoryBinding {
        repository,
        remote_id,
        installation_id,
    };
    let scope = match EnforcementScope::new(remote_id, app_id) {
        Ok(scope) => scope,
        Err(_) => return problem(StatusCode::CONFLICT, "ENFORCEMENT_NOT_CONFIGURED"),
    };
    let observations: Result<NativeEnforcement, ObservationError> =
        tokio::time::timeout(Duration::from_secs(35), async {
            let provider = state
                .enforcement_source
                .enforcement_provider_bound(&binding)
                .await
                .map_err(|_| ObservationError::Unavailable)?;
            let first = provider
                .native_enforcement(&scope)
                .await
                .map_err(observation_error)?;
            let second = provider
                .native_enforcement(&scope)
                .await
                .map_err(observation_error)?;
            if first != second
                || first.scope.repository_id() != remote_id
                || first.scope.app_id() != app_id
            {
                return Err(ObservationError::Moving);
            }
            Ok(first)
        })
        .await
        .unwrap_or(Err(ObservationError::Timeout));
    drop(permit);
    match resolve(&state, actor, repository).await {
        Ok(Some(after)) if after == before => {}
        Ok(Some(after)) if after.role != "ADMIN" => {
            return problem(StatusCode::FORBIDDEN, "ADMIN_REQUIRED");
        }
        Ok(_) => return problem(StatusCode::CONFLICT, "ENFORCEMENT_CONTEXT_CHANGED"),
        Err(ResolveError::Forbidden) => return problem(StatusCode::FORBIDDEN, "ADMIN_REQUIRED"),
        Err(ResolveError::Unavailable) => {
            return problem(StatusCode::SERVICE_UNAVAILABLE, "ENFORCEMENT_UNAVAILABLE");
        }
    }
    let first = match observations {
        Ok(facts) => facts,
        Err(ObservationError::Moving) => {
            return problem(StatusCode::CONFLICT, "ENFORCEMENT_CONFIGURATION_MOVING");
        }
        Err(ObservationError::RateLimited(seconds)) => {
            let seconds = seconds.clamp(1, u64::from(u32::MAX)) as u32;
            if specspace_infrastructure::native_enforcement_backoff::defer(
                &state.database,
                before.organization,
                repository,
                &before.remote_id,
                &before.installation_id,
                seconds,
            )
            .await
            .is_err()
            {
                return problem(StatusCode::SERVICE_UNAVAILABLE, "ENFORCEMENT_UNAVAILABLE");
            }
            return rate_limited(seconds);
        }
        Err(ObservationError::Unavailable | ObservationError::Timeout) => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "ENFORCEMENT_OBSERVATION_UNAVAILABLE",
            );
        }
    };
    let assessment = assess(&first);
    let checked_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Json(EnforcementReport {
        repository_id: repository,
        repository_version: before.repository_version,
        app_id: app_id.to_string(),
        checked_at_unix,
        fully_enforced: assessment.fully_enforced(),
        squash_enabled: assessment.squash_configured,
        hidden_bypass_lists: assessment.hidden_bypass_lists,
        assessment,
    })
    .into_response()
}

enum ResolveError {
    Forbidden,
    Unavailable,
}
enum ObservationError {
    Moving,
    RateLimited(u64),
    Unavailable,
    Timeout,
}
fn observation_error(error: EnforcementError) -> ObservationError {
    match error {
        EnforcementError::Provider(GitError::RateLimited {
            retry_after_seconds,
        }) => ObservationError::RateLimited(retry_after_seconds.unwrap_or(60).clamp(1, 86_400)),
        _ => ObservationError::Unavailable,
    }
}
async fn resolve(
    state: &AppState,
    actor: Uuid,
    repository: Uuid,
) -> Result<Option<Context>, ResolveError> {
    let context = sqlx::query_as::<_, Context>(
        "SELECT r.organization_id AS organization,r.remote_id,r.installation_id,r.check_app_id,r.ref_configuration_version AS repository_version,m.role,l.version AS member_version,u.review_authority_version AS user_version,r.provider,r.default_branch FROM repositories r JOIN memberships m ON m.organization_id=r.organization_id AND m.user_id=$2 JOIN review_member_authority l ON l.organization_id=m.organization_id AND l.user_id=m.user_id JOIN users u ON u.id=m.user_id WHERE r.id=$1 AND u.status='ACTIVE'"
    ).bind(repository).bind(actor).fetch_optional(&state.database).await.map_err(|error| {
        tracing::warn!(?error, "native enforcement authorization lookup failed");
        ResolveError::Unavailable
    })?;
    let Some(context) = context else {
        return Ok(None);
    };
    if context.role != "ADMIN" {
        return Err(ResolveError::Forbidden);
    }
    Ok(Some(context))
}

fn problem(status: StatusCode, code: &'static str) -> Response {
    proposals::problem(
        status,
        code,
        "לא ניתן לאמת כעת את מדיניות ההגנה של המאגר.",
        status == StatusCode::SERVICE_UNAVAILABLE || status == StatusCode::TOO_MANY_REQUESTS,
        None,
    )
}

fn rate_limited(seconds: u32) -> Response {
    let mut response = problem(StatusCode::TOO_MANY_REQUESTS, "PROVIDER_RATE_LIMITED");
    if let Ok(value) = HeaderValue::from_str(&seconds.max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}
