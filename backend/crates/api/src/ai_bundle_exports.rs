use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use specspace_application::ai_bundle::{BundleCoverageIndex, BundleScope};
use specspace_infrastructure::ai_bundles::{BundleExportError, BundleExportRequest, PgAiBundles};
use uuid::Uuid;

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportRequest {
    expected_head_sha: String,
    scope: BundleScope,
    #[serde(default)]
    related_document_ids: Vec<String>,
    #[serde(default)]
    coverage_index: Option<BundleCoverageIndex>,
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
    Router::new()
        .route(
            "/api/v1/proposals/{proposal}/exports/preview",
            post(preview),
        )
        .route("/api/v1/proposals/{proposal}/exports", post(reserve))
        .route(
            "/api/v1/proposals/{proposal}/exports/{bundle}/renew",
            post(renew),
        )
        .route("/api/v1/proposals/{proposal}/exports/{bundle}", get(status))
        .route(
            "/api/v1/proposals/{proposal}/exports/{bundle}/download",
            post(download),
        )
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports/{bundle}/renew",operation_id="renewAiBundleExport",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("bundle"=Uuid,Path),("X-Expected-Actor"=String,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header),("Idempotency-Key"=String,Header)),responses((status=202,body=ExportAccepted),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn renew(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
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
    let Ok(Path((proposal, source_bundle))) = path else {
        return proposals::invalid_query();
    };
    let key = match proposals::operation_key(&headers) {
        Ok(key) => key,
        Err(error) => return error.into_response(),
    };
    if !state.bundle_storage_configured() {
        return export_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "OBJECT_STORAGE_UNAVAILABLE",
        );
    }
    match PgAiBundles::new(state.database.clone())
        .renew(actor.user_id, proposal, source_bundle, &key)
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
        Err(error) => export_error(error),
    }
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ExportPreview {
    scope: String,
    document_count: usize,
    referenced_asset_count: usize,
    source_bytes: usize,
    character_count: usize,
    rough_token_estimate: usize,
    estimated_uncompressed_archive_bytes: usize,
    suggested_document_groups: Vec<Vec<String>>,
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports/preview",operation_id="previewAiBundleExport",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("X-Expected-Actor"=String,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=ExportRequest,responses((status=200,body=ExportPreview),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn preview(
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
        Err(_) => return export_problem(StatusCode::BAD_REQUEST, "INVALID_BUNDLE_EXPORT"),
    };
    let intent = BundleExportRequest {
        proposal_id,
        actor_id: actor.user_id,
        expected_head_sha: request.expected_head_sha,
        scope: request.scope,
        related_document_ids: request.related_document_ids,
        coverage_index: request.coverage_index,
    };
    let lease = match PgAiBundles::new(state.database.clone())
        .preview_export(&intent)
        .await
    {
        Ok(lease) => lease,
        Err(error) => return export_error(error),
    };
    let provider = match state.books.provider_for_worker(lease.repository_id).await {
        Ok(provider) => provider,
        Err(_) => return export_problem(StatusCode::SERVICE_UNAVAILABLE, "PROVIDER_UNAVAILABLE"),
    };
    let estimate = match specspace_infrastructure::bundle_assembly::estimate(
        std::sync::Arc::new(
            specspace_infrastructure::bundle_assembly::GitProviderBundleSource(provider),
        ),
        &lease,
    )
    .await
    {
        Ok(estimate) => estimate,
        Err(specspace_infrastructure::bundle_assembly::BundleAssemblyError::InvalidSnapshot) => {
            return export_problem(StatusCode::CONFLICT, "EXPORT_CONTEXT_CHANGED");
        }
        Err(specspace_infrastructure::bundle_assembly::BundleAssemblyError::TooLarge) => {
            return export_problem(StatusCode::UNPROCESSABLE_ENTITY, "EXPORT_SIZE_LIMIT");
        }
        Err(_) => {
            return export_problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "EXPORT_PREVIEW_UNAVAILABLE",
            );
        }
    };
    Json(ExportPreview {
        scope: match intent.scope {
            BundleScope::Full => "full",
            BundleScope::Related => "related",
        }
        .into(),
        document_count: estimate.document_count,
        referenced_asset_count: estimate.referenced_asset_count,
        source_bytes: estimate.source_bytes,
        character_count: estimate.character_count,
        rough_token_estimate: estimate.approximate_context_tokens,
        estimated_uncompressed_archive_bytes: estimate.estimated_archive_bytes,
        suggested_document_groups: estimate.suggested_document_groups,
    })
    .into_response()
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
    if !state.bundle_storage_configured() {
        return proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "OBJECT_STORAGE_UNAVAILABLE",
            "שירות אחסון החבילות אינו זמין כעת.",
            true,
            Some(serde_json::json!({"retry_after_seconds":5})),
        );
    }
    let intent = BundleExportRequest {
        proposal_id,
        actor_id: actor.user_id,
        expected_head_sha: request.expected_head_sha,
        scope: request.scope,
        related_document_ids: request.related_document_ids,
        coverage_index: request.coverage_index,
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
        Err(BundleExportError::PolicyDisabled) => proposals::problem(
            StatusCode::FORBIDDEN,
            "EXTERNAL_EXPORT_DISABLED",
            "מדיניות הארגון אינה מאפשרת ייצוא למודל חיצוני.",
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

#[derive(sqlx::FromRow)]
struct ExportStatusRow {
    bundle_id: Uuid,
    proposal_id: Uuid,
    state: String,
    file_count: Option<i32>,
    archive_bytes: Option<i64>,
    character_count: Option<i64>,
    error_code: Option<String>,
    expires_at: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ExportStatus {
    bundle_id: Uuid,
    proposal_id: Uuid,
    state: String,
    file_count: Option<i32>,
    archive_bytes: Option<i64>,
    character_count: Option<i64>,
    error_code: Option<String>,
    expires_at: String,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ExportDownload {
    url: String,
    expires_in_seconds: u32,
}

#[utoipa::path(get,path="/api/v1/proposals/{proposal}/exports/{bundle}",operation_id="getAiBundleExportStatus",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("bundle"=Uuid,Path),("X-Expected-Actor"=String,Header)),responses((status=200,body=ExportStatus),(status=401,body=ErrorBody),(status=404,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    if let Err(error) = auth::verify_actor(&headers, &actor) {
        return error.into_response();
    }
    let Ok(Path((proposal, bundle))) = path else {
        return proposals::invalid_query();
    };
    let row: Option<ExportStatusRow> = match sqlx::query_as::<_, ExportStatusRow>("SELECT b.id,b.proposal_id,CASE WHEN b.status IN ('PREPARING','READY') AND (NOT o.external_ai_export_enabled OR o.policy_version<>b.policy_version) THEN 'REVOKED' WHEN b.status='READY' AND b.expires_at<=clock_timestamp() THEN 'EXPIRING' ELSE b.status END,b.file_count,b.archive_bytes,b.character_count,b.error_code,b.expires_at::text FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN organizations o ON o.id=b.organization_id JOIN memberships m ON m.organization_id=b.organization_id AND m.user_id=$3 JOIN users u ON u.id=m.user_id WHERE b.id=$2 AND b.proposal_id=$1 AND u.status='ACTIVE' AND (b.actor_id=$3 OR p.owner_id=$3 OR p.author_id=$3 OR m.role IN ('MAINTAINER','ADMIN') OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=b.organization_id AND c.proposal_id=p.id AND c.user_id=$3 AND c.access='EDIT'))")
        .bind(proposal).bind(bundle).bind(actor.user_id).fetch_optional(&state.database).await{Ok(row)=>row,Err(_)=>return proposals::problem(StatusCode::SERVICE_UNAVAILABLE,"UNAVAILABLE","לא ניתן לקרוא את מצב הייצוא.",true,None)};
    match row {
        Some(row) => Json(ExportStatus {
            bundle_id: row.bundle_id,
            proposal_id: row.proposal_id,
            state: row.state,
            file_count: row.file_count,
            archive_bytes: row.archive_bytes,
            character_count: row.character_count,
            error_code: row.error_code,
            expires_at: row.expires_at,
        })
        .into_response(),
        None => proposals::problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "הייצוא המבוקש אינו זמין.",
            false,
            None,
        ),
    }
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports/{bundle}/download",operation_id="createAiBundleExportDownload",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("bundle"=Uuid,Path),("X-Expected-Actor"=String,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),responses((status=200,body=ExportDownload),(status=401,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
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
    let Ok(Path((proposal, bundle))) = path else {
        return proposals::invalid_query();
    };
    let key:Option<String>=match sqlx::query_scalar("SELECT b.storage_key FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN memberships m ON m.organization_id=b.organization_id AND m.user_id=$3 JOIN users u ON u.id=m.user_id WHERE b.id=$2 AND b.proposal_id=$1 AND b.status='READY' AND b.expires_at>clock_timestamp() AND b.storage_key IS NOT NULL AND u.status='ACTIVE' AND (b.renewal_of IS NOT NULL OR (p.head_sha=b.export_head_sha AND p.base_sha=b.base_sha)) AND EXISTS(SELECT 1 FROM organizations o WHERE o.id=b.organization_id AND o.external_ai_export_enabled AND o.policy_version=b.policy_version) AND (b.actor_id=$3 OR p.owner_id=$3 OR p.author_id=$3 OR m.role IN ('MAINTAINER','ADMIN') OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=b.organization_id AND c.proposal_id=p.id AND c.user_id=$3 AND c.access='EDIT'))")
        .bind(proposal).bind(bundle).bind(actor.user_id).fetch_optional(&state.database).await{Ok(key)=>key,Err(_)=>return proposals::problem(StatusCode::SERVICE_UNAVAILABLE,"UNAVAILABLE","לא ניתן להכין את קישור ההורדה.",true,None)};
    let Some(key) = key else {
        return proposals::problem(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "החבילה אינה זמינה להורדה.",
            false,
            None,
        );
    };
    let Some(storage) = state.bundle_storage.as_ref() else {
        return proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "OBJECT_STORAGE_UNAVAILABLE",
            "שירות אחסון החבילות אינו זמין כעת.",
            true,
            None,
        );
    };
    match storage.signed_get(&key).await {
        Ok(url) => Json(ExportDownload {
            url: url.to_string(),
            expires_in_seconds: 900,
        })
        .into_response(),
        Err(_) => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "OBJECT_STORAGE_UNAVAILABLE",
            "לא ניתן להכין את קישור ההורדה.",
            true,
            None,
        ),
    }
}

fn export_error(error: BundleExportError) -> Response {
    match error {
        BundleExportError::Invalid => {
            export_problem(StatusCode::BAD_REQUEST, "INVALID_BUNDLE_EXPORT")
        }
        BundleExportError::NotFound => export_problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
        BundleExportError::Forbidden => {
            export_problem(StatusCode::FORBIDDEN, "PROPOSAL_EDIT_FORBIDDEN")
        }
        BundleExportError::PolicyDisabled => {
            export_problem(StatusCode::FORBIDDEN, "EXTERNAL_EXPORT_DISABLED")
        }
        BundleExportError::Stale | BundleExportError::IdempotencyMismatch => {
            export_problem(StatusCode::CONFLICT, "EXPORT_CONTEXT_CHANGED")
        }
        BundleExportError::Unavailable => export_problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "EXPORT_PREVIEW_UNAVAILABLE",
        ),
    }
}

fn export_problem(status: StatusCode, code: &'static str) -> Response {
    proposals::problem(
        status,
        code,
        "לא ניתן להכין אומדן ייצוא. יש לבדוק הרשאות ואת מצב הענף.",
        status.is_server_error(),
        None,
    )
}
