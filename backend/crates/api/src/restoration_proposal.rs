use crate::{AppState, ErrorBody, auth, proposals, specification};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use specspace_application::{
    book::BookError,
    revert::{RevertPreparationError, prepare_revert},
};
use specspace_git_adapter::CommitSha;
use specspace_infrastructure::{
    merges::MergeStoreError,
    restorations::{PgRestorations, RestorationError},
};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreProposalRequest {
    repository_id: Uuid,
    expected_main_sha: String,
    plan_fingerprint: String,
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/history/{commit}/revert-proposal", post(create))
}

#[utoipa::path(
    post,
    path = "/api/v1/history/{commit}/revert-proposal",
    operation_id = "createRestorationProposal",
    security(("sessionCookie" = [])),
    params(
        ("commit" = String, Path),
        ("X-Expected-Actor" = String, Header),
        ("Origin" = String, Header),
        ("X-XSRF-TOKEN" = String, Header),
        ("Idempotency-Key" = String, Header)
    ),
    request_body = RestoreProposalRequest,
    responses((status = 202, body = proposals::CreationAccepted, description = "Inverse proposal and durable restoration job reserved", headers(("Location" = String, description = "Authorized job status URL"))), (status = 400, body = ErrorBody), (status = 401, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody))
)]
async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
    payload: Result<Json<RestoreProposalRequest>, axum::extract::rejection::JsonRejection>,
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
    let Ok(Path(commit)) = path else {
        return proposals::invalid_query();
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
    let key = match proposals::operation_key(&headers) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    let merge_sha = match CommitSha::parse(&commit) {
        Ok(sha) => sha,
        Err(_) => {
            return proposals::problem(
                StatusCode::BAD_REQUEST,
                "INVALID_MERGE_SHA",
                "מזהה המיזוג אינו תקין.",
                false,
                None,
            );
        }
    };
    let expected_main = match CommitSha::parse(&payload.expected_main_sha) {
        Ok(sha) => sha,
        Err(_) => {
            return proposals::problem(
                StatusCode::BAD_REQUEST,
                "INVALID_MAIN_SHA",
                "מזהה גרסת main אינו תקין.",
                false,
                None,
            );
        }
    };
    if payload.plan_fingerprint.len() != 64
        || !payload
            .plan_fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_PLAN_FINGERPRINT",
            "תוכנית השחזור אינה תקינה.",
            false,
            None,
        );
    }
    let source = match state
        .merges
        .restoration_source(actor.user_id, payload.repository_id, merge_sha.as_str())
        .await
    {
        Ok(Some(source)) => source,
        Ok(None) | Err(MergeStoreError::Invalid | MergeStoreError::NotFound) => {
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
                "לא ניתן לאמת את המיזוג כעת.",
                true,
                None,
            );
        }
    };
    let store = PgRestorations::new(state.database.clone());
    match store
        .existing(
            actor.user_id,
            &source,
            &expected_main,
            &payload.plan_fingerprint,
            &key,
        )
        .await
    {
        Ok(Some(ticket)) => return proposals::accepted(ticket),
        Ok(None) => {}
        Err(error) => return failure(error),
    }
    let provider = match state.restoration_provider(payload.repository_id).await {
        Ok(provider) => provider,
        Err(error) => return specification::failure(error),
    };
    let prepared = match prepare_revert(provider.as_ref(), &merge_sha).await {
        Ok(prepared) => prepared,
        Err(RevertPreparationError::Provider(error)) => {
            return specification::failure(BookError::Provider(error));
        }
        Err(_) => {
            return proposals::problem(
                StatusCode::CONFLICT,
                "RESTORATION_NOT_SAFE",
                "הגרסה הראשית השתנתה או שלא ניתן להכין תוכנית שחזור בטוחה. יש לטעון תצוגה מקדימה חדשה.",
                false,
                None,
            );
        }
    };
    if prepared.before_commit.as_str() != source.merge_parent_sha
        || prepared.current_main != expected_main
        || prepared.plan_fingerprint != payload.plan_fingerprint
    {
        return proposals::problem(
            StatusCode::CONFLICT,
            "RESTORATION_PREVIEW_STALE",
            "תצוגת השחזור השתנתה. יש לבדוק אותה מחדש לפני פתיחת ההצעה.",
            false,
            Some(serde_json::json!({
                "current_main_sha": prepared.current_main.as_str(),
                "plan_fingerprint": prepared.plan_fingerprint,
            })),
        );
    }
    match store
        .reserve(
            actor.user_id,
            &source,
            &prepared.before_commit,
            &prepared.current_main,
            &prepared.plan_fingerprint,
            &key,
        )
        .await
    {
        Ok(ticket) => proposals::accepted(ticket),
        Err(error) => failure(error),
    }
}

fn failure(error: RestorationError) -> Response {
    match error {
        RestorationError::Invalid => proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_RESTORATION_REQUEST",
            "בקשת השחזור אינה תקינה.",
            false,
            None,
        ),
        RestorationError::NotFound => proposals::problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "המיזוג המבוקש אינו זמין.",
            false,
            None,
        ),
        RestorationError::Forbidden => proposals::problem(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "אין הרשאה לפתוח הצעת שחזור במאגר זה.",
            false,
            None,
        ),
        RestorationError::Stale => proposals::problem(
            StatusCode::CONFLICT,
            "RESTORATION_SOURCE_CHANGED",
            "מקור השחזור השתנה. יש לטעון את ההיסטוריה מחדש.",
            false,
            None,
        ),
        RestorationError::BranchTaken | RestorationError::IdempotencyMismatch => {
            proposals::problem(
                StatusCode::CONFLICT,
                "RESTORATION_CONFLICT",
                "ההצעה או מזהה הפעולה כבר משויכים לבקשה אחרת.",
                false,
                None,
            )
        }
        RestorationError::Unavailable => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "UNAVAILABLE",
            "לא ניתן לפתוח את הצעת השחזור כעת.",
            true,
            None,
        ),
    }
}
