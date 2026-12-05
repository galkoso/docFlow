use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use specspace_application::delivery::RegisteredDevelopmentRepository;
use uuid::Uuid;

pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/organizations/{organization}/development-repositories",
        post(register).layer(DefaultBodyLimit::max(8 * 1024)),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(utoipa::ToSchema)]
pub(crate) struct RegistrationRequest {
    remote_id: u64,
    installation_id: u64,
    github_full_name: String,
}

#[utoipa::path(post,path="/api/v1/organizations/{organization}/development-repositories",operation_id="registerDevelopmentRepository",security(("sessionCookie"=[])),params(("organization"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=RegistrationRequest,responses((status=201,body=RegisteredDevelopmentRepository),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
async fn register(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<Uuid>, axum::extract::rejection::PathRejection>,
    body: Result<Json<RegistrationRequest>, axum::extract::rejection::JsonRejection>,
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
    let Ok(Path(organization)) = path else {
        return proposals::invalid_query();
    };
    let request = match body {
        Ok(Json(request)) => request,
        Err(error) => {
            return proposals::problem(
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                },
                "INVALID_REPOSITORY_REGISTRATION",
                "פרטי המאגר אינם תקינים.",
                false,
                None,
            );
        }
    };
    match state
        .development_repository_registrar()
        .register(
            actor.user_id,
            organization,
            request.remote_id,
            request.installation_id,
            &request.github_full_name,
        )
        .await
    {
        Ok(repository) => (StatusCode::CREATED, Json(repository)).into_response(),
        Err("FORBIDDEN") => proposals::problem(
            StatusCode::FORBIDDEN,
            "DEVELOPMENT_REPOSITORY_ADMIN_REQUIRED",
            "נדרשת הרשאת מנהל בארגון.",
            false,
            None,
        ),
        Err("INVALID") => proposals::problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_REPOSITORY_REGISTRATION",
            "מזהי המאגר או שמו אינם תקינים.",
            false,
            None,
        ),
        Err("MISMATCH") => proposals::problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "GITHUB_REPOSITORY_MISMATCH",
            "מזהה המאגר ושמו אינם תואמים לפרטי GitHub.",
            false,
            None,
        ),
        Err("CONFLICT") => proposals::problem(
            StatusCode::CONFLICT,
            "DEVELOPMENT_REPOSITORY_EXISTS",
            "המאגר כבר רשום בארגון.",
            false,
            None,
        ),
        Err("PROVIDER") => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "GITHUB_UNAVAILABLE",
            "לא ניתן לאמת כרגע את המאגר מול GitHub.",
            true,
            None,
        ),
        Err(_) => proposals::problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "REPOSITORY_REGISTRATION_UNAVAILABLE",
            "לא ניתן להשלים כרגע את רישום המאגר.",
            true,
            None,
        ),
    }
}
