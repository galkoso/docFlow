use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde::Serialize;
use specspace_infrastructure::merges::MergeStoreError;
use uuid::Uuid;

#[derive(Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    repository_id: Uuid,
}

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
    Router::new().route("/api/v1/history", get(history))
}

#[utoipa::path(
    get,
    path = "/api/v1/history",
    operation_id = "listMergeHistory",
    security(("sessionCookie" = [])),
    params(HistoryQuery),
    responses((status = 200, body = [MergeHistoryItem]), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody), (status = 503, body = ErrorBody))
)]
async fn history(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    query: Result<Query<HistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    let Ok(Query(query)) = query else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_HISTORY_QUERY",
            "יש לבחור מאגר תקין.",
            false,
            None,
        );
    };
    match state
        .merges
        .history(actor.user_id, query.repository_id)
        .await
    {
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
