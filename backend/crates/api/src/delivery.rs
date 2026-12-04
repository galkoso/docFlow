use crate::{ApiError, AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use specspace_application::delivery::DeliveryTransitionRequest;
use specspace_infrastructure::delivery::{DeliveryError, PgDelivery};
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/proposals/{proposal}/delivery",
        post(transition).layer(DefaultBodyLimit::max(8192)),
    )
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/delivery",operation_id="transitionProposalDeliveryStatus",security(("sessionCookie"=[])),
    params(("proposal"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),
    request_body=DeliveryTransitionRequest,
    responses((status=200,body=specspace_application::delivery::DeliveryTransitionResult),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn transition(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<DeliveryTransitionRequest>, axum::extract::rejection::JsonRejection>,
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
        return problem(StatusCode::BAD_REQUEST, "INVALID_DELIVERY_TRANSITION");
    };
    match PgDelivery::new(state.database.clone())
        .transition(actor.user_id, proposal, body)
        .await
    {
        Ok(result) => Json(result).into_response(),
        Err(error) => failure(error),
    }
}

fn failure(error: DeliveryError) -> Response {
    let (status, code, retryable) = match error {
        DeliveryError::Invalid(code) => (StatusCode::UNPROCESSABLE_ENTITY, code, false),
        DeliveryError::NotFound => (StatusCode::NOT_FOUND, "NOT_FOUND", false),
        DeliveryError::Forbidden => (StatusCode::FORBIDDEN, "DELIVERY_REVIEWER_REQUIRED", false),
        DeliveryError::Stale => (StatusCode::CONFLICT, "DELIVERY_STATUS_STALE", false),
        DeliveryError::StateChanged => (StatusCode::CONFLICT, "PROPOSAL_NOT_EDITABLE", false),
        DeliveryError::Conflict => (StatusCode::CONFLICT, "DELIVERY_REQUEST_CONFLICT", false),
        DeliveryError::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "DELIVERY_UNAVAILABLE",
            true,
        ),
    };
    (
        status,
        Json(ErrorBody {
            error: ApiError {
                code,
                message_he: "לא ניתן לשנות את מצב המסירה ללא הרשאה וראיות מתאימות.",
                trace_id: Uuid::new_v4(),
                retryable,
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
                message_he: "פרטי שינוי המסירה אינם תקינים.",
                trace_id: Uuid::new_v4(),
                retryable: false,
                field_errors: serde_json::Value::Object(serde_json::Map::new()),
                details: None,
            },
        }),
    )
        .into_response()
}
