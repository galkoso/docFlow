use crate::{ApiError, AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use specspace_infrastructure::base_updates::{
    BaseUpdateAccepted, BaseUpdateError, BaseUpdateRequest,
};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/proposals/{proposal}/refresh-base",
            post(request).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/v1/proposals/{proposal}/conflicts",
            get(conflict_summary),
        )
        .route(
            "/api/v1/proposals/{proposal}/conflicts/content",
            get(conflict_content),
        )
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefreshBaseBody {
    expected_head_sha: String,
    expected_target_sha: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RefreshBaseAccepted {
    proposal_id: Uuid,
    operation_id: Uuid,
    job_id: Uuid,
    replayed: bool,
}

#[utoipa::path(
    post,
    path = "/api/v1/proposals/{proposal}/refresh-base",
    operation_id = "refreshProposalBase",
    security(("sessionCookie" = [])),
    params(("proposal" = Uuid, Path), ("X-Expected-Actor" = Uuid, Header), ("Origin" = String, Header), ("X-XSRF-TOKEN" = String, Header), ("Idempotency-Key" = String, Header)),
    request_body = RefreshBaseBody,
    responses(
        (status = 202, body = RefreshBaseAccepted, description = "Durable expected-head merge of main into the proposal branch was accepted", headers(("Location" = String), ("Retry-After" = String))),
        (status = 400, body = ErrorBody), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 413, body = ErrorBody), (status = 503, body = ErrorBody)
    )
)]
pub(crate) async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<RefreshBaseBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    if let Err(error) = auth::verify_write(&state, &headers, &actor) {
        return error.into_response();
    }
    let Ok(Path(proposal)) = path else {
        return proposals::invalid_query();
    };
    let Ok(Json(body)) = body else {
        return problem(StatusCode::BAD_REQUEST, "INVALID_BASE_UPDATE", false);
    };
    let key = match headers
        .get_all("Idempotency-Key")
        .iter()
        .collect::<Vec<_>>()
        .as_slice()
    {
        [one] => one.to_str().ok().filter(|value| {
            (1..=200).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_graphic())
        }),
        _ => None,
    };
    let Some(key) = key else {
        return problem(StatusCode::BAD_REQUEST, "IDEMPOTENCY_KEY_REQUIRED", false);
    };
    let request = BaseUpdateRequest {
        expected_head: body.expected_head_sha,
        expected_target: body.expected_target_sha,
    };
    match state
        .base_updates
        .reserve(actor.user_id, proposal, key, request, state.bound_source())
        .await
    {
        Ok(accepted) => accepted_response(accepted),
        Err(error) => store_error(error),
    }
}

fn accepted_response(accepted: BaseUpdateAccepted) -> Response {
    let job = accepted.job_id;
    let mut response = (
        StatusCode::ACCEPTED,
        Json(RefreshBaseAccepted {
            proposal_id: accepted.proposal_id,
            operation_id: accepted.operation_id,
            job_id: accepted.job_id,
            replayed: accepted.replayed,
        }),
    )
        .into_response();
    if let Ok(location) = HeaderValue::from_str(&format!("/api/v1/jobs/{job}")) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
    response
}

fn store_error(error: BaseUpdateError) -> Response {
    let (status, code, retryable) = match error {
        BaseUpdateError::Invalid => (StatusCode::BAD_REQUEST, "INVALID_BASE_UPDATE", false),
        BaseUpdateError::NotFound => (StatusCode::NOT_FOUND, "NOT_FOUND", false),
        BaseUpdateError::Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN", false),
        BaseUpdateError::Stale => (StatusCode::CONFLICT, "BASE_UPDATE_STALE", false),
        BaseUpdateError::Busy => (StatusCode::CONFLICT, "PROPOSAL_BUSY", true),
        BaseUpdateError::IdempotencyMismatch => {
            (StatusCode::CONFLICT, "IDEMPOTENCY_MISMATCH", false)
        }
        BaseUpdateError::LeaseLost => (StatusCode::SERVICE_UNAVAILABLE, "JOB_LEASE_LOST", true),
        BaseUpdateError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "BASE_UPDATE_UNAVAILABLE",
            true,
        ),
        BaseUpdateError::ConflictStageMissing => {
            (StatusCode::NOT_FOUND, "CONFLICT_STAGE_NOT_FOUND", false)
        }
        BaseUpdateError::ConflictStageUnsupported => {
            (StatusCode::CONFLICT, "CONFLICT_STAGE_UNSUPPORTED", false)
        }
    };
    problem(status, code, retryable)
}

fn problem(status: StatusCode, code: &'static str, retryable: bool) -> Response {
    (
        status,
        Json(ErrorBody {
            error: ApiError {
                code,
                message_he: "לא ניתן לעדכן את בסיס ההצעה.",
                trace_id: Uuid::new_v4(),
                retryable,
                field_errors: serde_json::json!({}),
                details: None,
            },
        }),
    )
        .into_response()
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct BaseUpdateResult {
    pub disposition: String,
    pub new_head_sha: Option<String>,
    pub observed_main_sha: Option<String>,
    pub conflict_manifest: Option<serde_json::Value>,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConflictContentQuery {
    path: String,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConflictContent {
    pub path: String,
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ConflictSummary {
    pub proposal_id: Uuid,
    pub conflict_manifest: serde_json::Value,
    pub recorded_at: String,
}

#[utoipa::path(
    get,
    path = "/api/v1/proposals/{proposal}/conflicts",
    operation_id = "getProposalConflicts",
    security(("sessionCookie" = [])),
    params(("proposal" = Uuid, Path), ("X-Expected-Actor" = Uuid, Header)),
    responses((status = 200, body = ConflictSummary), (status = 400, body = ErrorBody), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 503, body = ErrorBody))
)]
pub(crate) async fn conflict_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    query: Result<
        Query<crate::review_configuration::NoQuery>,
        axum::extract::rejection::QueryRejection,
    >,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    let (Ok(Path(proposal)), Ok(())) = (path, query.map(|_| ())) else {
        return proposals::invalid_query();
    };
    match state
        .base_updates
        .conflict_summary(actor.user_id, proposal)
        .await
    {
        Ok(summary) => Json(ConflictSummary {
            proposal_id: proposal,
            conflict_manifest: summary.manifest,
            recorded_at: summary.recorded_at.to_rfc3339(),
        })
        .into_response(),
        Err(error) => store_error(error),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/proposals/{proposal}/conflicts/content",
    operation_id = "getProposalConflictContent",
    security(("sessionCookie" = [])),
    params(("proposal" = Uuid, Path), ("path" = String, Query), ("X-Expected-Actor" = Uuid, Header)),
    responses((status = 200, body = ConflictContent), (status = 400, body = ErrorBody), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody))
)]
pub(crate) async fn conflict_content(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    query: Result<Query<ConflictContentQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    let (Ok(Path(proposal)), Ok(Query(query))) = (path, query) else {
        return proposals::invalid_query();
    };
    match state
        .base_updates
        .conflict_content(actor.user_id, proposal, &query.path, state.bound_source())
        .await
    {
        Ok(content) => Json(ConflictContent {
            path: content.path,
            base: content.base,
            ours: content.ours,
            theirs: content.theirs,
        })
        .into_response(),
        Err(error) => store_error(error),
    }
}

#[derive(sqlx::FromRow)]
struct BaseUpdateStatusRow {
    job_id: Uuid,
    proposal_id: Uuid,
    state: String,
    attempts: i32,
    result: Option<serde_json::Value>,
    error_code: Option<String>,
    disposition: Option<String>,
    new_head_sha: Option<String>,
    observed_main_sha: Option<String>,
    conflict_manifest: Option<serde_json::Value>,
}

pub(crate) async fn job_status(state: &AppState, actor: Uuid, job: Uuid) -> Option<Response> {
    let row = sqlx::query_as::<_, BaseUpdateStatusRow>(
        "SELECT j.id AS job_id,i.proposal_id,j.state,j.attempts,j.result,o.error_code,x.disposition,x.new_head_sha,x.observed_main_sha,x.conflict_manifest FROM jobs j JOIN proposal_base_update_intents i ON i.job_id=j.id AND i.organization_id=j.organization_id JOIN git_operations o ON o.id=i.operation_id AND o.organization_id=i.organization_id LEFT JOIN proposal_base_update_results x ON x.operation_id=i.operation_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=$2 JOIN users u ON u.id=m.user_id WHERE j.id=$1 AND u.status='ACTIVE'",
    )
    .bind(job)
    .bind(actor)
    .fetch_optional(&state.database)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return None,
        Err(_) => {
            return Some(problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "JOB_UNAVAILABLE",
                true,
            ));
        }
    };
    let result = row.result.unwrap_or(serde_json::Value::Null);
    let base_update = row.disposition.map(|disposition| BaseUpdateResult {
        disposition,
        new_head_sha: row.new_head_sha,
        observed_main_sha: row.observed_main_sha,
        conflict_manifest: row.conflict_manifest,
    });
    Some(
        Json(crate::proposals::JobStatus {
            job_id: row.job_id,
            kind: "UPDATE_PROPOSAL_BASE".into(),
            state: row.state,
            attempts: row.attempts,
            proposal_id: Some(row.proposal_id),
            phase: result
                .get("phase")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("QUEUED")
                .to_owned(),
            error_code: row.error_code,
            creation: None,
            save: None,
            save_failure: None,
            comparison: None,
            review: None,
            base_update,
        })
        .into_response(),
    )
}
