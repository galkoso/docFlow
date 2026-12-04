use super::*;
use crate::checks::{
    CheckError, CheckState, CommitCheckScope, MAX_REQUIRED_CHECK_OBSERVATIONS,
    RequiredCheckProvider,
};
use serde_json::json;
use std::collections::HashMap;

const OTHER: &str = "2222222222222222222222222222222222222222";

struct RequiredState {
    run_pages: Mutex<HashMap<u16, Value>>,
    status_pages: Mutex<HashMap<u16, Value>>,
    requests: AtomicUsize,
}
async fn runs(
    State(state): State<Arc<RequiredState>>,
    Path(sha): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    request_headers: HeaderMap,
) -> Response {
    headers(&request_headers);
    assert_eq!(sha, HEAD);
    assert_eq!(query.get("filter").map(String::as_str), Some("latest"));
    assert_eq!(query.get("per_page").map(String::as_str), Some("100"));
    let page = query["page"].parse::<u16>().unwrap();
    state.requests.fetch_add(1, Ordering::SeqCst);
    Json(
        state
            .run_pages
            .lock()
            .unwrap()
            .get(&page)
            .cloned()
            .unwrap_or_else(|| json!({"total_count":0,"check_runs":[]})),
    )
    .into_response()
}
async fn statuses(
    State(state): State<Arc<RequiredState>>,
    Path(sha): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    request_headers: HeaderMap,
) -> Response {
    headers(&request_headers);
    assert_eq!(sha, HEAD);
    assert_eq!(query.get("per_page").map(String::as_str), Some("100"));
    let page = query["page"].parse::<u16>().unwrap();
    state.requests.fetch_add(1, Ordering::SeqCst);
    Json(
        state
            .status_pages
            .lock()
            .unwrap()
            .get(&page)
            .cloned()
            .unwrap_or_else(|| json!({"sha":HEAD,"total_count":0,"statuses":[]})),
    )
    .into_response()
}

fn run(id: u64, name: &str, app: Option<u64>, status: &str, conclusion: Value) -> Value {
    json!({"id":id,"name":name,"head_sha":HEAD,"app":app.map(|id|json!({"id":id})),"status":status,"conclusion":conclusion})
}
fn fixture(
    run_pages: HashMap<u16, Value>,
    status_pages: HashMap<u16, Value>,
) -> (GitHub, Arc<RequiredState>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(RequiredState {
        run_pages: Mutex::new(run_pages),
        status_pages: Mutex::new(status_pages),
        requests: AtomicUsize::new(0),
    });
    let app = Router::new()
        .route("/repos/synthetic/specs/commits/{sha}/check-runs", get(runs))
        .route("/repos/synthetic/specs/commits/{sha}/status", get(statuses))
        .with_state(state.clone());
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let address = std_listener.local_addr().unwrap();
    let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let adapter = GitHub::configured(
        "synthetic/specs",
        "synthetic-only",
        &format!("http://{address}"),
        &format!("http://{address}/graphql"),
    )
    .unwrap()
    .bound_to(42)
    .unwrap();
    (adapter, state, server)
}
fn scope() -> CommitCheckScope {
    CommitCheckScope::new(42, CommitSha::parse(HEAD).unwrap()).unwrap()
}
fn headers(headers: &HeaderMap) {
    assert_eq!(headers["accept"], "application/vnd.github+json");
    assert_eq!(headers["x-github-api-version"], "2026-03-10");
    assert_eq!(headers["authorization"], "Bearer synthetic-only");
}
#[tokio::test]
async fn reads_check_runs_and_commit_statuses_for_the_exact_commit() {
    let mut runs = HashMap::new();
    runs.insert(
        1,
        json!({"total_count":2,"check_runs":[
            run(1,"specspace/review-policy",Some(7),"completed",json!("success")),
            run(2,"ci/build",Some(8),"in_progress",Value::Null)
        ]}),
    );
    let mut statuses = HashMap::new();
    statuses.insert(
        1,
        json!({"sha":HEAD,"total_count":1,"statuses":[{"id":4,"context":"legacy/ci","state":"success"}]}),
    );
    let (provider, state, server) = fixture(runs, statuses);
    let evidence = provider
        .required_check_observations(&scope())
        .await
        .unwrap();
    assert_eq!(evidence.len(), 3);
    assert!(evidence.iter().any(|item| {
        item.context == "specspace/review-policy"
            && item.app_id == Some(7)
            && item.state == CheckState::Success
    }));
    assert!(
        evidence
            .iter()
            .any(|item| item.context == "ci/build" && item.state == CheckState::Pending)
    );
    assert!(evidence.iter().any(|item| {
        item.context == "legacy/ci" && item.app_id.is_none() && item.state == CheckState::Success
    }));
    assert_eq!(state.requests.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn pagination_is_complete_bounded_and_detects_moving_counts() {
    let first: Vec<_> = (1..=100)
        .map(|id| run(id, "ci/build", Some(8), "completed", json!("success")))
        .collect();
    let second = vec![run(101, "ci/build", Some(8), "completed", json!("success"))];
    let mut runs = HashMap::new();
    runs.insert(1, json!({"total_count":101,"check_runs":first}));
    runs.insert(2, json!({"total_count":101,"check_runs":second}));
    let (provider, state, server) = fixture(runs, HashMap::new());
    assert_eq!(
        provider
            .required_check_observations(&scope())
            .await
            .unwrap()
            .len(),
        101
    );
    assert_eq!(state.requests.load(Ordering::SeqCst), 3);
    server.abort();

    let mut runs = HashMap::new();
    runs.insert(
        1,
        json!({"total_count":101,"check_runs":(1..=100).map(|id|run(id,"ci/build",Some(8),"completed",json!("success"))).collect::<Vec<_>>()}),
    );
    runs.insert(2, json!({"total_count":102,"check_runs":[run(101,"ci/build",Some(8),"completed",json!("success")),run(102,"ci/build",Some(8),"completed",json!("success"))]}));
    let (provider, _, server) = fixture(runs, HashMap::new());
    assert_eq!(
        provider
            .required_check_observations(&scope())
            .await
            .err()
            .unwrap(),
        CheckError::InvalidResponse
    );
    server.abort();
}

#[tokio::test]
async fn mismatched_commit_oversized_and_unbound_scopes_fail_closed() {
    let (provider, state, server) = fixture(HashMap::new(), HashMap::new());
    assert!(CommitCheckScope::new(0, CommitSha::parse(HEAD).unwrap()).is_err());
    assert_eq!(
        provider
            .required_check_observations(
                &CommitCheckScope::new(43, CommitSha::parse(HEAD).unwrap()).unwrap()
            )
            .await
            .err()
            .unwrap(),
        CheckError::InvalidInput
    );
    assert_eq!(state.requests.load(Ordering::SeqCst), 0);
    server.abort();

    let mut statuses = HashMap::new();
    statuses.insert(1, json!({"sha":OTHER,"total_count":0,"statuses":[]}));
    let (provider, _, server) = fixture(HashMap::new(), statuses);
    assert_eq!(
        provider
            .required_check_observations(&scope())
            .await
            .err()
            .unwrap(),
        CheckError::IdentityMismatch
    );
    server.abort();

    let mut runs = HashMap::new();
    runs.insert(
        1,
        json!({"total_count":MAX_REQUIRED_CHECK_OBSERVATIONS+1,"check_runs":[]}),
    );
    let (provider, _, server) = fixture(runs, HashMap::new());
    assert!(matches!(
        provider.required_check_observations(&scope()).await,
        Err(CheckError::Provider(crate::GitError::ResponseTooLarge))
    ));
    server.abort();
}
