use crate::{AppState, ErrorBody, auth, proposals, review_configuration::NoQuery};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use specspace_infrastructure::ref_refresh::{PgRefRefresh, RefRefreshError as E};
use uuid::Uuid;
#[derive(serde::Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RefRefreshRequest {}
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct RefRefreshResult {
    pub request_id: Uuid,
    pub proposal_id: Uuid,
    pub state: String,
}
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/proposals/{proposal}/ref-refresh",
            post(request).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/proposals/{proposal}/ref-refresh/{request}",
            get(status),
        )
}
async fn actor(
    state: &AppState,
    headers: &HeaderMap,
    write: bool,
) -> Result<Uuid, auth::AuthFailure> {
    let actor = auth::authenticate(state, headers).await?;
    auth::verify_actor(headers, &actor)?;
    if write {
        auth::verify_write(state, headers, &actor)?;
    }
    Ok(actor.user_id)
}
#[utoipa::path(post,path="/api/v1/proposals/{proposal}/ref-refresh",operation_id="requestRefRefresh",security(("sessionCookie"=[])),
 params(("proposal"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Idempotency-Key"=String,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=RefRefreshRequest,
 responses((status=202,body=RefRefreshResult,description="Durable observation request accepted or replayed; refs have not necessarily been observed",headers(("Location"=String),("Retry-After"=String))),
 (status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),(status=429,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn request(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    query: Result<Query<NoQuery>, axum::extract::rejection::QueryRejection>,
    body: Result<Json<RefRefreshRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match actor(&state, &headers, true).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let (Ok(Path(proposal)), Ok(_)) = (path, query) else {
        return proposals::invalid_query();
    };
    if let Err(error) = body {
        return proposals::problem(
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            },
            "INVALID_REF_REFRESH",
            "פרטי בקשת הרענון אינם תקינים.",
            false,
            None,
        );
    }
    let key = match proposals::operation_key(&headers) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    match PgRefRefresh::new(state.database)
        .request(actor, proposal, &key)
        .await
    {
        Ok(ticket) => {
            let location = format!(
                "/api/v1/proposals/{proposal}/ref-refresh/{}",
                ticket.request_id
            );
            let mut response = (
                StatusCode::ACCEPTED,
                Json(RefRefreshResult {
                    request_id: ticket.request_id,
                    proposal_id: proposal,
                    state: "ACCEPTED".into(),
                }),
            )
                .into_response();
            if let Ok(value) = HeaderValue::from_str(&location) {
                response.headers_mut().insert(header::LOCATION, value);
            }
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
            response
        }
        Err(e) => failure(e),
    }
}
#[utoipa::path(get,path="/api/v1/proposals/{proposal}/ref-refresh/{request}",operation_id="refRefreshStatus",security(("sessionCookie"=[])),
 params(("proposal"=Uuid,Path),("request"=Uuid,Path),("X-Expected-Actor"=Uuid,Header)),
 responses((status=200,body=RefRefreshResult,description="Current request scope and observation status; never performs provider IO"),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
    query: Result<Query<NoQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let actor = match actor(&state, &headers, false).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let (Ok(Path((proposal, request))), Ok(_)) = (path, query) else {
        return proposals::invalid_query();
    };
    match PgRefRefresh::new(state.database)
        .status(actor, proposal, request)
        .await
    {
        Ok(value) => Json(RefRefreshResult {
            request_id: request,
            proposal_id: proposal,
            state: value.state.into(),
        })
        .into_response(),
        Err(e) => failure(e),
    }
}
fn failure(error: E) -> Response {
    let (status, code, message, retry) = match error {
        E::NotFound => (
            StatusCode::NOT_FOUND,
            "REF_REFRESH_NOT_FOUND",
            "בקשת הרענון אינה זמינה בהרשאות הנוכחיות.",
            false,
        ),
        E::Conflict => (
            StatusCode::CONFLICT,
            "REF_REFRESH_CONFLICT",
            "לא ניתן להשתמש בבקשת הרענון עבור מצב ההצעה הנוכחי.",
            false,
        ),
        E::Quota => (
            StatusCode::TOO_MANY_REQUESTS,
            "REF_REFRESH_QUOTA",
            "מכסת בקשות הרענון הושגה. אפשר לנסות שוב בעוד דקה.",
            true,
        ),
        E::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "REF_REFRESH_UNAVAILABLE",
            "לא ניתן לבדוק את בקשת הרענון כרגע. אפשר לנסות שוב עם אותו מזהה.",
            true,
        ),
    };
    let mut response = proposals::problem(status, code, message, retry, None);
    if retry {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_static(if status == StatusCode::TOO_MANY_REQUESTS {
                "60"
            } else {
                "2"
            }),
        );
    }
    response
}
