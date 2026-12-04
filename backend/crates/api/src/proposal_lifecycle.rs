use crate::{ApiError, AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use specspace_application::comparison_reader::RepositoryBinding;
use specspace_domain::BranchName;
use specspace_git_adapter::{CommitSha, GitError};
use specspace_infrastructure::proposal_lifecycle::{
    PgProposalLifecycle, ProposalLifecycleError, ProposalLifecycleResult,
};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/proposals/{proposal}/close",
            post(close).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/v1/proposals/{proposal}/reopen",
            post(reopen).layer(DefaultBodyLimit::max(4096)),
        )
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseBody {
    expected_version: i64,
    reason: String,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReopenBody {
    expected_version: i64,
    expected_head_sha: String,
}
#[derive(Serialize, utoipa::ToSchema)]
pub struct LifecycleResult {
    proposal_id: Uuid,
    state: String,
    version: i64,
    head_sha: String,
}
impl From<ProposalLifecycleResult> for LifecycleResult {
    fn from(value: ProposalLifecycleResult) -> Self {
        Self {
            proposal_id: value.proposal,
            state: value.state,
            version: value.version,
            head_sha: value.head,
        }
    }
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/close",operation_id="closeProposal",security(("sessionCookie"=[])),
    params(("proposal"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=CloseBody,
    responses((status=200,body=LifecycleResult),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn close(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<CloseBody>, axum::extract::rejection::JsonRejection>,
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
        return problem(StatusCode::BAD_REQUEST, "INVALID_CLOSE_REQUEST");
    };
    match PgProposalLifecycle::new(state.database.clone())
        .close(actor.user_id, proposal, body.expected_version, &body.reason)
        .await
    {
        Ok(result) => Json(LifecycleResult::from(result)).into_response(),
        Err(error) => failure(error),
    }
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/reopen",operation_id="reopenProposal",security(("sessionCookie"=[])),
    params(("proposal"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=ReopenBody,
    responses((status=200,body=LifecycleResult),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn reopen(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ReopenBody>, axum::extract::rejection::JsonRejection>,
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
        return problem(StatusCode::BAD_REQUEST, "INVALID_REOPEN_REQUEST");
    };
    let store = PgProposalLifecycle::new(state.database.clone());
    let context = match store
        .reopen_context(
            actor.user_id,
            proposal,
            body.expected_version,
            &body.expected_head_sha,
        )
        .await
    {
        Ok(context) => context,
        Err(error) => return failure(error),
    };
    let (Ok(remote_id), Ok(installation_id), Ok(branch), Ok(expected_head)) = (
        context.remote_id.parse::<u64>(),
        context.installation_id.parse::<u64>(),
        BranchName::parse(context.branch.clone()),
        CommitSha::parse(context.head.clone()),
    ) else {
        return failure(ProposalLifecycleError::Unavailable);
    };
    let binding = RepositoryBinding {
        repository: context.repository,
        remote_id,
        installation_id,
    };
    let provider = match state.bound_source().provider_bound(&binding).await {
        Ok(provider) => provider,
        Err(_) => return failure(ProposalLifecycleError::Unavailable),
    };
    let observed = match provider.branch_head(&branch).await {
        Ok(head) => head,
        Err(GitError::BranchMissing) => return failure(ProposalLifecycleError::Stale),
        Err(_) => return failure(ProposalLifecycleError::Unavailable),
    };
    if observed != expected_head {
        return failure(ProposalLifecycleError::Stale);
    }
    match store
        .reopen(
            actor.user_id,
            proposal,
            context.version,
            &context.head,
            observed.as_str(),
        )
        .await
    {
        Ok(result) => Json(LifecycleResult::from(result)).into_response(),
        Err(error) => failure(error),
    }
}

fn failure(error: ProposalLifecycleError) -> Response {
    let (status, code, message) = match error {
        ProposalLifecycleError::Invalid => (
            StatusCode::BAD_REQUEST,
            "INVALID_LIFECYCLE_ACTION",
            "בקשת שינוי מצב ההצעה אינה תקינה.",
        ),
        ProposalLifecycleError::NotFound => {
            (StatusCode::NOT_FOUND, "NOT_FOUND", "המשאב המבוקש לא נמצא.")
        }
        ProposalLifecycleError::Forbidden => {
            (StatusCode::FORBIDDEN, "FORBIDDEN", "נדרשת הרשאת מנהל הצעה.")
        }
        ProposalLifecycleError::Stale => (
            StatusCode::CONFLICT,
            "PROPOSAL_CONTEXT_CHANGED",
            "מצב ההצעה או ענף Git השתנו. יש לרענן ולבדוק שוב.",
        ),
        ProposalLifecycleError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "LIFECYCLE_UNAVAILABLE",
            "לא ניתן להשלים את שינוי מצב ההצעה כרגע.",
        ),
    };
    (
        status,
        Json(ErrorBody {
            error: ApiError {
                code,
                message_he: message,
                trace_id: Uuid::new_v4(),
                retryable: status == StatusCode::SERVICE_UNAVAILABLE,
                field_errors: serde_json::Value::Object(serde_json::Map::new()),
                details: None,
            },
        }),
    )
        .into_response()
}
fn problem(status: StatusCode, code: &'static str) -> Response {
    (
        status,
        Json(ErrorBody {
            error: ApiError {
                code,
                message_he: "יש לבדוק את פרטי הבקשה.",
                trace_id: Uuid::new_v4(),
                retryable: false,
                field_errors: serde_json::Value::Object(serde_json::Map::new()),
                details: None,
            },
        }),
    )
        .into_response()
}
