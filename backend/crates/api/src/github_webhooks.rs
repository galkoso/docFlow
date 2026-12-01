use crate::{ApiError, AppState, ErrorBody};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use specspace_git_adapter::webhooks::{GitHubWebhookVerifier, MAX_WEBHOOK_BYTES, WebhookError};
use specspace_infrastructure::github_webhooks::{
    PgGitHubWebhooks, WebhookAdmission, WebhookStoreError,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::Uuid;
pub(crate) struct Receiver {
    verifier: Arc<GitHubWebhookVerifier>,
    journal: PgGitHubWebhooks,
    slots: Arc<Semaphore>,
}
impl AppState {
    pub fn configure_github_webhooks(&mut self, secret: &[u8]) -> Result<(), WebhookError> {
        self.github_webhooks = Some(Arc::new(Receiver {
            verifier: Arc::new(GitHubWebhookVerifier::new(secret)?),
            journal: PgGitHubWebhooks::new(self.database.clone()),
            slots: Arc::new(Semaphore::new(2)),
        }));
        Ok(())
    }
    pub fn github_webhooks_configured(&self) -> bool {
        self.github_webhooks.is_some()
    }
}
pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/webhooks/git/github",
        post(receive).layer(DefaultBodyLimit::disable()),
    )
}
#[utoipa::path(post,path="/api/v1/webhooks/git/github",operation_id="githubWebhook",security(("githubWebhookSignature"=[])),
 params(("X-Hub-Signature-256"=String,Header,description="HMAC-SHA256 of the exact request bytes"),("X-GitHub-Delivery"=Uuid,Header),("X-GitHub-Event"=String,Header)),
 request_body(content=serde_json::Value,content_type="application/json",description="Provider payload, at most 25MiB; verified before parsing and retained only as a digest and connection identity"),
 responses((status=202,description="Durable registered-repository wake accepted or exactly replayed; no provider state was applied"),(status=204,description="Authenticated ping, unsubscribed event or unregistered connection ignored"),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=409,body=ErrorBody),(status=413,body=ErrorBody),(status=429,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn receive(State(state): State<AppState>, request: Request) -> Response {
    let Some(receiver) = state.github_webhooks else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "WEBHOOK_NOT_CONFIGURED",
            "קליטת אירועי GitHub אינה מוגדרת.",
            true,
            Some(30),
        );
    };
    match tokio::time::timeout(Duration::from_secs(8), receiver.receive(request)).await {
        Ok(response) => response,
        Err(_) => fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "WEBHOOK_TIMED_OUT",
            "קליטת האירוע לא הושלמה בזמן. ניתן לשלוח שוב את אותה מסירה.",
            true,
            Some(2),
        ),
    }
}
fn single(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value.into())
}
impl Receiver {
    async fn receive(&self, request: Request) -> Response {
        let permit = match self.slots.clone().try_acquire_owned() {
            Ok(v) => v,
            Err(_) => {
                return fail(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "WEBHOOK_BUSY",
                    "קליטת האירועים עמוסה. ניתן לשלוח שוב את אותה מסירה.",
                    true,
                    Some(2),
                );
            }
        };
        let (parts, body) = request.into_parts();
        let Some(signature) = single(&parts.headers, "x-hub-signature-256").filter(|v| {
            v.len() == 71
                && v.starts_with("sha256=")
                && v.as_bytes()[7..].iter().all(u8::is_ascii_hexdigit)
        }) else {
            return fail(
                StatusCode::UNAUTHORIZED,
                "WEBHOOK_SIGNATURE_INVALID",
                "חתימת האירוע אינה תקינה.",
                false,
                None,
            );
        };
        let (Some(delivery), Some(event), Some(content_type)) = (
            single(&parts.headers, "x-github-delivery"),
            single(&parts.headers, "x-github-event"),
            single(&parts.headers, "content-type"),
        ) else {
            return invalid();
        };
        if parts.uri.query().is_some()
            || !content_type
                .split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
            || parts.headers.contains_key(header::CONTENT_ENCODING)
        {
            return invalid();
        }
        let bytes = match to_bytes(body, MAX_WEBHOOK_BYTES).await {
            Ok(bytes) => bytes,
            Err(error) => {
                return if std::error::Error::source(&error)
                    .is_some_and(|e| e.is::<http_body_util::LengthLimitError>())
                {
                    fail(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "WEBHOOK_TOO_LARGE",
                        "האירוע חורג מהמגבלה של 25MiB.",
                        false,
                        None,
                    )
                } else {
                    invalid()
                };
            }
        };
        let verifier = self.verifier.clone();
        // The blocking task owns the permit and bytes through cancellation.
        let result = tokio::task::spawn_blocking(move || {
            let result = verifier.verify(&delivery, &event, &signature, &bytes);
            (result, permit)
        })
        .await;
        let (verified, _permit) = match result {
            Ok(v) => v,
            Err(_) => return unavailable(),
        };
        let verified = match verified {
            Ok(v) => v,
            Err(WebhookError::Signature) => {
                return fail(
                    StatusCode::UNAUTHORIZED,
                    "WEBHOOK_SIGNATURE_INVALID",
                    "חתימת האירוע אינה תקינה.",
                    false,
                    None,
                );
            }
            Err(WebhookError::TooLarge) => {
                return fail(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "WEBHOOK_TOO_LARGE",
                    "האירוע חורג מהמגבלה של 25MiB.",
                    false,
                    None,
                );
            }
            Err(_) => return invalid(),
        };
        match self.journal.accept(&verified).await {
            Ok(WebhookAdmission::Ignored) => StatusCode::NO_CONTENT.into_response(),
            Ok(WebhookAdmission::Accepted | WebhookAdmission::Replayed) => {
                StatusCode::ACCEPTED.into_response()
            }
            Err(WebhookStoreError::Conflict) => fail(
                StatusCode::CONFLICT,
                "WEBHOOK_DELIVERY_CONFLICT",
                "מזהה המסירה כבר משויך לאירוע אחר.",
                false,
                None,
            ),
            Err(WebhookStoreError::Quota) => fail(
                StatusCode::TOO_MANY_REQUESTS,
                "WEBHOOK_QUOTA",
                "מכסת קליטת האירועים הושגה. ניתן לשלוח שוב מאוחר יותר.",
                true,
                Some(60),
            ),
            Err(WebhookStoreError::Unavailable) => unavailable(),
        }
    }
}
fn invalid() -> Response {
    fail(
        StatusCode::BAD_REQUEST,
        "WEBHOOK_ENVELOPE_INVALID",
        "פרטי האירוע אינם תקינים.",
        false,
        None,
    )
}
fn unavailable() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "WEBHOOK_UNAVAILABLE",
        "לא ניתן לשמור את האירוע כעת. ניתן לשלוח שוב את אותה מסירה.",
        true,
        Some(2),
    )
}
fn fail(
    status: StatusCode,
    code: &'static str,
    message: &'static str,
    retryable: bool,
    delay: Option<u32>,
) -> Response {
    let mut response = (
        status,
        Json(ErrorBody {
            error: ApiError {
                code,
                message_he: message,
                trace_id: Uuid::new_v4(),
                retryable,
                field_errors: serde_json::json!({}),
                details: None,
            },
        }),
    )
        .into_response();
    if let Some(delay) = delay {
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_str(&delay.to_string()).expect("numeric retry delay"),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use hmac::{Hmac, Mac};
    use http_body_util::BodyExt;
    use sha2::Sha256;
    use tower::ServiceExt;
    const KEY: &[u8] = b"synthetic webhook HTTP secret";
    fn state() -> AppState {
        AppState::new(
            sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(Duration::from_millis(50))
                .connect_lazy("postgres://invalid:invalid@127.0.0.1:1/specspace")
                .unwrap(),
        )
    }
    fn request(body: Vec<u8>, event: &str) -> Request<Body> {
        let mut mac = Hmac::<Sha256>::new_from_slice(KEY).unwrap();
        mac.update(&body);
        Request::builder()
            .method("POST")
            .uri("/api/v1/webhooks/git/github")
            .header("content-type", "application/json")
            .header("x-github-event", event)
            .header("x-github-delivery", uuid::Uuid::new_v4().to_string())
            .header(
                "x-hub-signature-256",
                format!("sha256={:x}", mac.finalize().into_bytes()),
            )
            .body(Body::from(body))
            .unwrap()
    }
    async fn code(response: Response) -> serde_json::Value {
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
    }
    #[tokio::test]
    async fn webhook_configuration_and_mac_authentication_do_not_fall_back_to_browser_identity() {
        let response = crate::router(state())
            .oneshot(request(b"{}".to_vec(), "push"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            code(response).await["error"]["code"],
            "WEBHOOK_NOT_CONFIGURED"
        );
        let mut state = state();
        state.configure_github_webhooks(KEY).unwrap();
        let app = crate::router(state);
        let mut bad = request(b"invalid JSON".to_vec(), "push");
        bad.headers_mut().insert(
            "x-hub-signature-256",
            HeaderValue::from_static(
                "sha256=0000000000000000000000000000000000000000000000000000000000000000",
            ),
        );
        bad.headers_mut().insert(
            "cookie",
            HeaderValue::from_static("specspace-session=untrusted"),
        );
        bad.headers_mut().insert(
            "x-expected-actor",
            HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).unwrap(),
        );
        let response = app.clone().oneshot(bad).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            code(response).await["error"]["code"],
            "WEBHOOK_SIGNATURE_INVALID"
        );
        assert_eq!(
            app.clone()
                .oneshot(request(b"invalid JSON".to_vec(), "push"))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            app.clone()
                .oneshot(request(
                    br#"{"zen":"synthetic","hook_id":1}"#.to_vec(),
                    "ping"
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let response = app
            .oneshot(request(
                br#"{"repository":{"id":42},"installation":{"id":7}}"#.to_vec(),
                "push",
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");
    }
    #[tokio::test]
    async fn webhook_route_counts_actual_bytes_and_rejects_ambiguous_headers_queries_and_encodings()
    {
        let mut state = state();
        state.configure_github_webhooks(KEY).unwrap();
        let app = crate::router(state);
        let large =
            serde_json::to_vec(&serde_json::json!({"zen":"x".repeat(11*1024*1024),"hook_id":1}))
                .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request(large, "ping"))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            app.clone()
                .oneshot(request(vec![b' '; MAX_WEBHOOK_BYTES + 1], "push"))
                .await
                .unwrap()
                .status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        for kind in 0..4 {
            let mut input = request(br#"{"zen":"synthetic","hook_id":1}"#.to_vec(), "ping");
            match kind {
                0 => {
                    input.headers_mut().append("x-hub-signature-256",HeaderValue::from_static("sha256=0000000000000000000000000000000000000000000000000000000000000000"));
                }
                1 => {
                    input.headers_mut().append(
                        "x-github-delivery",
                        HeaderValue::from_str(&uuid::Uuid::new_v4().to_string()).unwrap(),
                    );
                }
                2 => {
                    *input.uri_mut() = "/api/v1/webhooks/git/github?head=untrusted"
                        .parse()
                        .unwrap();
                }
                _ => {
                    input
                        .headers_mut()
                        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
                }
            }
            assert_eq!(
                app.clone().oneshot(input).await.unwrap().status(),
                if kind == 0 {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::BAD_REQUEST
                }
            );
        }
    }
    #[tokio::test]
    async fn webhook_capacity_is_shared_and_checked_before_body_collection() {
        let mut state = state();
        state.configure_github_webhooks(KEY).unwrap();
        let held = state
            .github_webhooks
            .as_ref()
            .unwrap()
            .slots
            .clone()
            .acquire_many_owned(2)
            .await
            .unwrap();
        let app = crate::router(state);
        let response = app
            .clone()
            .oneshot(request(b"{}".to_vec(), "push"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(code(response).await["error"]["code"], "WEBHOOK_BUSY");
        drop(held);
        assert_eq!(
            app.oneshot(request(
                br#"{"zen":"synthetic","hook_id":1}"#.to_vec(),
                "ping"
            ))
            .await
            .unwrap()
            .status(),
            StatusCode::NO_CONTENT
        );
    }
}
