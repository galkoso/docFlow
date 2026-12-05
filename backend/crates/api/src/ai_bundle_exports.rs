use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use specspace_application::ai_bundle::BundleScope;
use specspace_infrastructure::ai_bundles::{BundleExportError, BundleExportRequest, PgAiBundles};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportRequest {
    expected_head_sha: String,
    scope: BundleScope,
    #[serde(default)]
    related_document_ids: Vec<String>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ExportAccepted {
    bundle_id: Uuid,
    proposal_id: Uuid,
    job_id: Uuid,
    state: String,
    replayed: bool,
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/proposals/{proposal}/exports", post(reserve))
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports",operation_id="reserveAiBundleExport",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("X-Expected-Actor"=String,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header),("Idempotency-Key"=String,Header)),request_body=ExportRequest,responses((status=202,body=ExportAccepted),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn reserve(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ExportRequest>, axum::extract::rejection::JsonRejection>,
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
    let Ok(Path(proposal_id)) = path else {
        return proposals::invalid_query();
    };
    let request = match body {
        Ok(Json(request)) => request,
        Err(_) => {
            return proposals::problem(
                StatusCode::BAD_REQUEST,
                "INVALID_BUNDLE_EXPORT",
                "בקשת ייצוא החבילה אינה תקינה.",
                false,
                None,
            );
        }
    };
    let key = match proposals::operation_key(&headers) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    let intent = BundleExportRequest {
        proposal_id,
        actor_id: actor.user_id,
        expected_head_sha: request.expected_head_sha,
        scope: request.scope,
        related_document_ids: request.related_document_ids,
    };
    match PgAiBundles::new(state.database.clone())
        .reserve(&intent, &key)
        .await
    {
        Ok(ticket) => {
            let mut response = (
                StatusCode::ACCEPTED,
                Json(ExportAccepted {
                    bundle_id: ticket.bundle_id,
                    proposal_id: ticket.proposal_id,
                    job_id: ticket.job_id,
                    state: ticket.state,
                    replayed: ticket.replayed,
                }),
            )
                .into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("2"),
            );
            response
        }
        Err(BundleExportError::Invalid) => proposals::problem(
            StatusCode::BAD_REQUEST,
            "INVALID_BUNDLE_EXPORT",
            "בקשת ייצוא החבילה אינה תקינה.",
            false,
            None,
        ),
        Err(BundleExportError::NotFound) => proposals::problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "ההצעה המבוקשת אינה זמינה.",
            false,
            None,
        ),
        Err(BundleExportError::Forbidden) => proposals::problem(
            StatusCode::FORBIDDEN,
            "PROPOSAL_EDIT_FORBIDDEN",
            "אין הרשאה לערוך הצעה זו.",
            false,
            None,
        ),
        Err(BundleExportError::Stale | BundleExportError::IdempotencyMismatch) => {
            proposals::problem(
                StatusCode::CONFLICT,
                "EXPORT_CONTEXT_CHANGED",
                "הענף או בקשת הייצוא השתנו. יש לרענן לפני ניסיון נוסף.",
                false,
                None,
            )
        }
        Err(BundleExportError::Unavailable) => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "BUNDLE_EXPORT_UNAVAILABLE",
            "לא ניתן להכין את החבילה כעת.",
            true,
            None,
        ),
    }
}
