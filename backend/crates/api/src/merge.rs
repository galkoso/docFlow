use crate::{ApiError, AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use sha2::Digest;
use specspace_application::merge_admission::{MergeAccepted, MergeRequest};
use specspace_infrastructure::merges::{MergeAdmissionProviders, MergeStoreError, MergeTarget};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/proposals/{proposal}/review/snapshots/{snapshot}/merge",
        post(reserve).layer(DefaultBodyLimit::max(8192)),
    )
}
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeBody {
    expected_fingerprint: String,
}
#[utoipa::path(
    post,
    path = "/api/v1/proposals/{proposal}/review/snapshots/{snapshot}/merge",
    operation_id = "mergeApprovedProposal",
    security(("sessionCookie" = [])),
    params(
        ("proposal" = Uuid, Path),
        ("snapshot" = Uuid, Path),
        ("X-Expected-Actor" = Uuid, Header, description = "Actor captured with this merge intent"),
        ("Origin" = String, Header),
        ("X-XSRF-TOKEN" = String, Header),
        ("Idempotency-Key" = String, Header, description = "Stable key for replaying this merge request")
    ),
    request_body = MergeBody,
    responses(
        (status = 202, body = MergeAccepted, description = "Durable merge operation accepted or replayed; provider merge is asynchronous", headers(("Location" = String, description = "Actor-bound job status URL"))),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody),
        (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody),
        (status = 429, body = ErrorBody),
        (status = 503, body = ErrorBody)
    )
)]
pub(crate) async fn reserve(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
    body: Result<Json<MergeBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = auth::verify_actor(&headers, &actor) {
        return e.into_response();
    }
    if let Err(e) = auth::verify_write(&state, &headers, &actor) {
        return e.into_response();
    }
    let Ok(Path((proposal, snapshot))) = path else {
        return proposals::invalid_query();
    };
    let Ok(Json(body)) = body else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_MERGE_REQUEST",
            "בקשת המיזוג אינה תקינה.",
            false,
            None,
        );
    };
    let id = match headers
        .get_all("Idempotency-Key")
        .iter()
        .collect::<Vec<_>>()
        .as_slice()
    {
        [one] => one
            .to_str()
            .ok()
            .filter(|s| !s.is_empty() && s.len() <= 200 && s.bytes().all(|b| b.is_ascii_graphic()))
            .map(str::to_owned),
        _ => None,
    };
    let Some(id) = id else {
        return proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_IDEMPOTENCY_KEY",
            "נדרש מזהה פעולה תקין.",
            false,
            None,
        );
    };
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"specspace-merge-idempotency-v1\0");
    hasher.update(proposal.as_bytes());
    hasher.update((id.len() as u64).to_be_bytes());
    hasher.update(id.as_bytes());
    let digest = hasher.finalize();
    let mut request_bytes = [0u8; 16];
    request_bytes.copy_from_slice(&digest[..16]);
    request_bytes[6] = (request_bytes[6] & 0x0f) | 0x50;
    request_bytes[8] = (request_bytes[8] & 0x3f) | 0x80;
    let request_id = Uuid::from_bytes(request_bytes);
    let req = MergeRequest {
        request_id,
        expected_fingerprint: body.expected_fingerprint,
    };
    let accepted = state
        .merges
        .reserve(
            MergeTarget {
                actor: actor.user_id,
                proposal,
                snapshot,
            },
            req,
            MergeAdmissionProviders {
                refs: state.bound_source(),
                prs: state.pr_merge_read_source(),
                enforcement: state.enforcement_factory(),
                checks: state.required_check_factory(),
            },
        )
        .await;
    match accepted {
        Ok(result) => accepted_response(result),
        Err(error) => store_error(error),
    }
}
fn accepted_response(result: MergeAccepted) -> Response {
    let job = result.job_id;
    let mut response = (StatusCode::ACCEPTED, Json(result)).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!("/api/v1/jobs/{job}")) {
        response.headers_mut().insert(header::LOCATION, v);
    }
    response
}
fn store_error(e: MergeStoreError) -> Response {
    let (s, c, r) = match e {
        MergeStoreError::Invalid => (StatusCode::BAD_REQUEST, "INVALID_MERGE_REQUEST", false),
        MergeStoreError::NotFound => (StatusCode::NOT_FOUND, "NOT_FOUND", false),
        MergeStoreError::Forbidden => (StatusCode::FORBIDDEN, "FORBIDDEN", false),
        MergeStoreError::Stale => (StatusCode::CONFLICT, "MERGE_NOT_READY", false),
        MergeStoreError::Busy => (StatusCode::CONFLICT, "MERGE_BUSY", true),
        MergeStoreError::IdempotencyMismatch => {
            (StatusCode::CONFLICT, "IDEMPOTENCY_MISMATCH", false)
        }
        MergeStoreError::Fresh(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "MERGE_EVIDENCE_UNAVAILABLE",
            true,
        ),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "MERGE_UNAVAILABLE", true),
    };
    (
        s,
        Json(ErrorBody {
            error: ApiError {
                code: c,
                message_he: "לא ניתן להשלים את בקשת המיזוג.",
                trace_id: Uuid::new_v4(),
                retryable: r,
                field_errors: serde_json::json!({}),
                details: None,
            },
        }),
    )
        .into_response()
}
