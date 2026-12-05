use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use specspace_infrastructure::merges::MergeStoreError;
use uuid::Uuid;

#[derive(Serialize, utoipa::ToSchema)]
pub struct MergeHistoryItem {
    proposal_id: Uuid,
    number: i64,
    title: String,
    branch: String,
    merge_commit_sha: String,
    observed_main_sha: String,
    merged_at: String,
}

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/repositories/{repository}/merge-history",
        get(history),
    )
}

#[utoipa::path(
    get,
    path = "/api/v1/repositories/{repository}/merge-history",
    operation_id = "listMergeHistory",
    security(("sessionCookie" = [])),
    params(("repository" = Uuid, Path)),
    responses((status = 200, body = [MergeHistoryItem]), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody), (status = 503, body = ErrorBody))
)]
async fn history(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(repository): Path<Uuid>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    match state.merges.history(actor.user_id, repository).await {
        Ok(items) => Json(
            items
                .into_iter()
                .map(|item| MergeHistoryItem {
                    proposal_id: item.proposal_id,
                    number: item.number,
                    title: item.title,
                    branch: item.branch,
                    merge_commit_sha: item.merge_commit_sha,
                    observed_main_sha: item.observed_main_sha,
                    merged_at: item.merged_at.to_rfc3339(),
                })
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(MergeStoreError::Invalid | MergeStoreError::NotFound) => proposals::problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "המידע המבוקש אינו זמין.",
            false,
            None,
        ),
        Err(_) => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "לא ניתן לטעון את היסטוריית המיזוגים כעת.",
            true,
            None,
        ),
    }
}
