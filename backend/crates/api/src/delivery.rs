use crate::{ApiError, AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use specspace_application::{
    comparison_reader::RepositoryBinding,
    delivery::{DeliveryStatus, DeliveryTransitionRequest},
    pr_sync::PrProviderError,
};
use specspace_git_adapter::pull_requests::{
    PullRequestNumber, PullRequestRepositoryScope, PullRequestState,
};
use specspace_infrastructure::delivery::{DeliveryError, DeliveryProviderContext, PgDelivery};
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
    // Durable idempotency replay is resolved by the transaction below. Avoid
    // repeating external provider reads for an already committed request.
    let store = PgDelivery::new(state.database.clone());
    let Ok(Path(proposal)) = path else {
        return proposals::invalid_query();
    };
    let Ok(Json(body)) = body else {
        return problem(StatusCode::BAD_REQUEST, "INVALID_DELIVERY_TRANSITION");
    };
    let replay = match store
        .request_exists(actor.user_id, proposal, body.request_id)
        .await
    {
        Ok(exists) => exists,
        Err(error) => return failure(error),
    };
    let verified_development_pr = if body.status == DeliveryStatus::Implemented && !replay {
        let context = match store
            .implementation_context(actor.user_id, proposal, body.clone())
            .await
        {
            Ok(context) => context,
            Err(error) => return failure(error),
        };
        let Some((owner, repository)) = body.development_pull_request_repository() else {
            return failure(DeliveryError::Invalid("DEVELOPMENT_PULL_REQUEST_REQUIRED"));
        };
        let installation_id = match context.installation_id.parse::<u64>() {
            Ok(id) => id,
            Err(_) => return failure(DeliveryError::Unavailable),
        };
        let binding = match state
            .development_repository_resolver()
            .resolve(context.organization, installation_id, &owner, &repository)
            .await
        {
            Ok(binding) => binding,
            Err(PrProviderError::BindingChanged) => return failure(DeliveryError::Stale),
            Err(PrProviderError::Source(_)) => return failure(DeliveryError::Unavailable),
        };
        if binding.repository.is_nil()
            || binding.remote_id == 0
            || binding.installation_id != installation_id
        {
            return failure(DeliveryError::Stale);
        }
        let mut context = context;
        context.development_repository = Some(binding.clone());
        match verify_merged_development_pr(&state, &binding, &context).await {
            Ok(()) => Some(context),
            Err(error) => return failure(error),
        }
    } else {
        None
    };
    match store
        .transition(
            actor.user_id,
            proposal,
            body,
            verified_development_pr.as_ref(),
        )
        .await
    {
        Ok(result) => Json(result).into_response(),
        Err(error) => failure(error),
    }
}

async fn verify_merged_development_pr(
    state: &AppState,
    binding: &RepositoryBinding,
    context: &DeliveryProviderContext,
) -> Result<(), DeliveryError> {
    let Ok(number) = PullRequestNumber::new(context.pull_request_number) else {
        return Err(DeliveryError::Unavailable);
    };
    let provider = state
        .pr_lifecycle_provider_factory()
        .pr_lifecycle_provider_bound(binding)
        .await
        .map_err(|_| DeliveryError::Unavailable)?;
    let scope = PullRequestRepositoryScope::new(binding.remote_id)
        .map_err(|_| DeliveryError::Unavailable)?;
    let pull_request = provider
        .pull_request_lifecycle_in_repository(&scope, number)
        .await
        .map_err(|_| DeliveryError::Unavailable)?;
    let Some(merge_commit) = pull_request.merge_commit.as_ref() else {
        return Err(DeliveryError::Stale);
    };
    if pull_request.state != PullRequestState::Merged
        || pull_request.merged_at.is_none()
        || pull_request.repository_id != binding.remote_id
        || !pull_request
            .url
            .eq_ignore_ascii_case(&context.evidence_reference)
    {
        return Err(DeliveryError::Stale);
    }
    let git = state
        .bound_source()
        .provider_bound(binding)
        .await
        .map_err(|_| DeliveryError::Unavailable)?;
    let main = git
        .main_head()
        .await
        .map_err(|_| DeliveryError::Unavailable)?;
    if !git
        .is_ancestor(merge_commit, &main)
        .await
        .map_err(|_| DeliveryError::Unavailable)?
    {
        return Err(DeliveryError::Stale);
    }
    Ok(())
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
