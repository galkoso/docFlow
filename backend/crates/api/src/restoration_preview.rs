use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::{Deserialize, Serialize};
use specspace_application::revert::{RevertChange, RevertPreparationError, prepare_revert};
use specspace_git_adapter::CommitSha;
use specspace_infrastructure::merges::MergeStoreError;
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    merge_commit_sha: String,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PreviewChange {
    Delete { path: String },
    Restore { path: String, size: u64 },
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct RestorationPreview {
    merge_commit_sha: String,
    before_commit_sha: String,
    current_main_sha: String,
    plan_fingerprint: String,
    restore_bytes: u64,
    changes: Vec<PreviewChange>,
}

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/repositories/{repository}/restorations/preview",
        post(preview),
    )
}

#[utoipa::path(
    post,
    path = "/api/v1/repositories/{repository}/restorations/preview",
    operation_id = "previewRestoration",
    security(("sessionCookie" = [])),
    params(("repository" = Uuid, Path)),
    request_body = PreviewRequest,
    responses((status = 200, body = RestorationPreview), (status = 400, body = ErrorBody), (status = 401, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody))
)]
async fn preview(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Path(repository): Path<Uuid>,
    payload: Result<Json<PreviewRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    let Ok(Json(payload)) = payload else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_RESTORATION_REQUEST",
            "בקשת השחזור אינה תקינה.",
            false,
            None,
        );
    };
    let Ok(merge_sha) = CommitSha::parse(&payload.merge_commit_sha) else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_MERGE_SHA",
            "מזהה המיזוג אינו תקין.",
            false,
            None,
        );
    };
    match state
        .merges
        .may_restore(actor.user_id, repository, merge_sha.as_str())
        .await
    {
        Ok(true) => {}
        Ok(false) | Err(MergeStoreError::Invalid | MergeStoreError::NotFound) => {
            return proposals::problem(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                "המיזוג המבוקש אינו זמין.",
                false,
                None,
            );
        }
        Err(_) => {
            return proposals::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                "לא ניתן לבדוק את המיזוג כעת.",
                true,
                None,
            );
        }
    }
    let provider = match state.restoration_provider(repository).await {
        Ok(provider) => provider,
        Err(_) => {
            return proposals::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                "לא ניתן לקרוא את מאגר הקוד כעת.",
                true,
                None,
            );
        }
    };
    let prepared = match prepare_revert(provider.as_ref(), &merge_sha).await {
        Ok(prepared) => prepared,
        Err(
            RevertPreparationError::Plan(_)
            | RevertPreparationError::MergeNotOnMain
            | RevertPreparationError::MainAdvanced
            | RevertPreparationError::InvalidMergeCommit,
        ) => {
            return proposals::problem(
                StatusCode::CONFLICT,
                "RESTORATION_NOT_SAFE",
                "לא ניתן להכין שחזור בטוח למיזוג זה.",
                false,
                None,
            );
        }
        Err(RevertPreparationError::Provider(_)) => {
            return proposals::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                "לא ניתן לקרוא את היסטוריית המאגר כעת.",
                true,
                None,
            );
        }
    };
    // A membership or repository binding can be revoked while provider reads
    // are in flight; do not return the resulting plan under stale authority.
    match state
        .merges
        .may_restore(actor.user_id, repository, merge_sha.as_str())
        .await
    {
        Ok(true) => {}
        Ok(false) | Err(MergeStoreError::Invalid | MergeStoreError::NotFound) => {
            return proposals::problem(
                StatusCode::NOT_FOUND,
                "NOT_FOUND",
                "המיזוג המבוקש אינו זמין.",
                false,
                None,
            );
        }
        Err(_) => {
            return proposals::problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                "לא ניתן לאמת את הרשאת הגישה כעת.",
                true,
                None,
            );
        }
    }
    Json(RestorationPreview {
        merge_commit_sha: prepared.merged_commit.as_str().to_owned(),
        before_commit_sha: prepared.before_commit.as_str().to_owned(),
        current_main_sha: prepared.current_main.as_str().to_owned(),
        plan_fingerprint: prepared.plan_fingerprint,
        restore_bytes: prepared.plan.restore_bytes,
        changes: prepared
            .plan
            .changes
            .into_iter()
            .map(|change| match change {
                RevertChange::Delete { path } => PreviewChange::Delete {
                    path: path.as_str().to_owned(),
                },
                RevertChange::Restore { path, size, .. } => PreviewChange::Restore {
                    path: path.as_str().to_owned(),
                    size,
                },
            })
            .collect(),
    })
    .into_response()
}
