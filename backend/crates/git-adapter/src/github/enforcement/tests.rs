use super::*;
use axum::{
    Json, Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
struct StateData {
    rows: Mutex<HashMap<String, (StatusCode, Value)>>,
    calls: Mutex<Vec<String>>,
    mode: AtomicU8,
}
struct Fixture {
    adapter: GitHub,
    state: Arc<StateData>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn scope() -> EnforcementScope {
    EnforcementScope::new(42, 7).unwrap()
}
fn rule(kind: &str) -> Value {
    json!({"type":kind})
}
fn rules() -> Vec<Value> {
    vec![
        json!({"type":"pull_request","parameters":{"allowed_merge_methods":["squash"]}}),
        rule("non_fast_forward"),
        rule("deletion"),
        json!({"type":"required_status_checks","parameters":{"strict_required_status_checks_policy":true,"required_status_checks":[{"context":"specspace/review-policy","integration_id":7}]}}),
    ]
}
fn detail(id: u64, rules: Vec<Value>, bypass: Value) -> Value {
    json!({"id":id,"target":"branch","source_type":"Repository","source":"synthetic/specs","enforcement":"active","bypass_actors":bypass,"rules":rules,"name":"PRIVATE RULESET TITLE"})
}
fn effective(id: u64, rule: Value) -> Value {
    let mut rule = rule;
    rule["ruleset_id"] = json!(id);
    rule["ruleset_source_type"] = json!("Repository");
    rule["ruleset_source"] = json!("synthetic/specs");
    rule
}
async fn response(State(s): State<Arc<StateData>>, request: Request) -> Response {
    assert_eq!(request.method(), reqwest::Method::GET);
    assert_eq!(request.headers()["authorization"], "Bearer synthetic-only");
    assert_eq!(request.headers()["x-github-api-version"], "2026-03-10");
    let path = request
        .uri()
        .path_and_query()
        .unwrap()
        .as_str()
        .trim_start_matches("/repos/synthetic/specs")
        .to_owned();
    s.calls.lock().unwrap().push(path.clone());
    if path == "/branches/main/protection" {
        match s.mode.load(Ordering::SeqCst) {
            8 => {
                return (
                    StatusCode::FORBIDDEN,
                    [("retry-after", "17")],
                    Json(json!({})),
                )
                    .into_response();
            }
            9 => {
                return (
                    StatusCode::FORBIDDEN,
                    [("x-ratelimit-remaining", "0")],
                    Json(json!({})),
                )
                    .into_response();
            }
            _ => {}
        }
    }
    match s.mode.load(Ordering::SeqCst) {
        1 => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "17")],
                Json(json!({})),
            )
                .into_response();
        }
        2 => {
            return (
                StatusCode::FORBIDDEN,
                [("x-ratelimit-remaining", "0")],
                Json(json!({})),
            )
                .into_response();
        }
        3 => return (StatusCode::UNAUTHORIZED, Json(json!({}))).into_response(),
        4 => {
            return (
                StatusCode::FOUND,
                [("location", "http://127.0.0.1:9/never-follow")],
            )
                .into_response();
        }
        5 => return (StatusCode::ACCEPTED, Json(json!({}))).into_response(),
        6 => return (StatusCode::OK, "invalid-json").into_response(),
        7 => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))).into_response(),
        _ => {}
    }
    let rows = s.rows.lock().unwrap();
    let (status, body) = rows
        .get(&path)
        .unwrap_or_else(|| panic!("unexpected fixed API path {path}"));
    (*status, Json(body.clone())).into_response()
}
async fn fixture() -> Fixture {
    let update = json!({"type":"update","parameters":{"update_allows_fetch_and_merge":false}});
    let mut active: Vec<_> = rules().into_iter().map(|r| effective(1, r)).collect();
    active.push(effective(2, update.clone()));
    let state = Arc::new(StateData {
        rows: Mutex::new(HashMap::from([
            (
                "".into(),
                (
                    StatusCode::OK,
                    json!({"id":42,"full_name":"synthetic/specs","default_branch":"main","allow_squash_merge":true}),
                ),
            ),
            (
                "/rules/branches/main?per_page=100&page=1".into(),
                (StatusCode::OK, json!(active)),
            ),
            (
                "/rulesets/1?includes_parents=true".into(),
                (StatusCode::OK, detail(1, rules(), json!([]))),
            ),
            (
                "/rulesets/2?includes_parents=true".into(),
                (
                    StatusCode::OK,
                    detail(
                        2,
                        vec![update],
                        json!([{"actor_id":7,"actor_type":"Integration","bypass_mode":"pull_request"}]),
                    ),
                ),
            ),
            (
                "/branches/main/protection".into(),
                (
                    StatusCode::FORBIDDEN,
                    json!({"message":"PRIVATE PROVIDER FAILURE"}),
                ),
            ),
        ])),
        calls: Mutex::new(vec![]),
        mode: AtomicU8::new(0),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(response).with_state(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let adapter = GitHub::configured(
        "synthetic/specs",
        "synthetic-only",
        &base,
        &format!("{base}/graphql"),
    )
    .unwrap()
    .bound_to(42)
    .unwrap();
    Fixture {
        adapter,
        state,
        server,
    }
}
#[tokio::test]
async fn reads_exact_bound_main_and_keeps_hidden_bypass_distinct_from_empty() {
    let f = fixture().await;
    let result = f.adapter.native_enforcement(&scope()).await.unwrap();
    assert!(result.scope == scope());
    assert!(result.squash_enabled);
    assert!(result.classic.is_none());
    assert_eq!(result.rulesets.len(), 2);
    assert!(result.rulesets[0].bypass == Some(vec![]));
    assert!(
        result.rulesets[1].bypass
            == Some(vec![BypassActor::Integration {
                app_id: 7,
                pull_request_only: true
            }])
    );
    f.state
        .rows
        .lock()
        .unwrap()
        .get_mut("/rulesets/1?includes_parents=true")
        .unwrap()
        .1
        .as_object_mut()
        .unwrap()
        .remove("bypass_actors");
    let hidden = f.adapter.native_enforcement(&scope()).await.unwrap();
    assert!(hidden.rulesets[0].bypass.is_none());
    let before = f.state.calls.lock().unwrap().len();
    assert!(matches!(
        f.adapter
            .native_enforcement(&EnforcementScope::new(43, 7).unwrap())
            .await,
        Err(EnforcementError::InvalidInput)
    ));
    assert_eq!(f.state.calls.lock().unwrap().len(), before);
}
#[tokio::test]
async fn malformed_rebound_and_changed_catalogs_never_return_partial_proof() {
    for (path, field, value, error) in [
        ("", "id", json!(43), 0),
        ("", "default_branch", json!("master"), 0),
        ("/rulesets/1?includes_parents=true", "id", json!(2), 0),
        (
            "/rulesets/1?includes_parents=true",
            "source",
            json!("other/specs"),
            0,
        ),
        (
            "/rulesets/1?includes_parents=true",
            "enforcement",
            json!("evaluate"),
            1,
        ),
        (
            "/rulesets/1?includes_parents=true",
            "target",
            json!("tag"),
            1,
        ),
        ("/rulesets/1?includes_parents=true", "rules", json!([]), 1),
        (
            "/rulesets/1?includes_parents=true",
            "bypass_actors",
            Value::Null,
            2,
        ),
        (
            "/rulesets/1?includes_parents=true",
            "bypass_actors",
            json!([{"actor_type":"Integration","actor_id":0,"bypass_mode":"always"}]),
            2,
        ),
    ] {
        let f = fixture().await;
        f.state.rows.lock().unwrap().get_mut(path).unwrap().1[field] = value;
        let result = f.adapter.native_enforcement(&scope()).await;
        assert!(
            match error {
                0 => matches!(result, Err(EnforcementError::IdentityMismatch)),
                1 => matches!(result, Err(EnforcementError::ConfigurationChanged)),
                _ => result.is_err(),
            },
            "{path} {field}"
        );
    }
}
#[tokio::test]
async fn complete_pagination_is_local_bounded_and_duplicate_rules_fail_closed() {
    let f = fixture().await;
    let rules: Vec<_> = (0..100)
        .map(|n| rule(&format!("future_rule_{n}")))
        .collect();
    {
        let mut rows = f.state.rows.lock().unwrap();
        rows.insert(
            "/rules/branches/main?per_page=100&page=1".into(),
            (
                StatusCode::OK,
                json!(
                    rules
                        .iter()
                        .cloned()
                        .map(|r| effective(1, r))
                        .collect::<Vec<_>>()
                ),
            ),
        );
        rows.insert(
            "/rules/branches/main?per_page=100&page=2".into(),
            (StatusCode::OK, json!([])),
        );
        rows.insert(
            "/rulesets/1?includes_parents=true".into(),
            (StatusCode::OK, detail(1, rules, json!([]))),
        );
    }
    assert_eq!(
        f.adapter
            .native_enforcement(&scope())
            .await
            .unwrap()
            .rulesets[0]
            .rules
            .len(),
        100
    );
    assert!(
        f.state
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.ends_with("page=2"))
    );
    f.state
        .rows
        .lock()
        .unwrap()
        .get_mut("/rules/branches/main?per_page=100&page=2")
        .unwrap()
        .1 = json!([effective(1, rule("future_rule_0"))]);
    assert!(matches!(
        f.adapter.native_enforcement(&scope()).await,
        Err(EnforcementError::InvalidResponse)
    ));
    let many: Vec<_> = (1..=65).map(|n| effective(n, rule("deletion"))).collect();
    f.state
        .rows
        .lock()
        .unwrap()
        .get_mut("/rules/branches/main?per_page=100&page=1")
        .unwrap()
        .1 = json!(many);
    assert!(matches!(
        f.adapter.native_enforcement(&scope()).await,
        Err(EnforcementError::Incomplete)
    ));
}
#[tokio::test]
async fn response_failures_and_cooldowns_remain_typed_without_redirects_or_writes() {
    let f = fixture().await;
    for mode in 1..=7 {
        f.state.mode.store(mode, Ordering::SeqCst);
        let result = f.adapter.native_enforcement(&scope()).await;
        assert!(match mode {
            1 => matches!(
                result,
                Err(EnforcementError::Provider(GitError::RateLimited {
                    retry_after_seconds: Some(17)
                }))
            ),
            2 => matches!(
                result,
                Err(EnforcementError::Provider(GitError::RateLimited { .. }))
            ),
            3 => matches!(
                result,
                Err(EnforcementError::Provider(GitError::Unauthorized))
            ),
            4 => matches!(
                result,
                Err(EnforcementError::Provider(GitError::ProviderRejected))
            ),
            5 => matches!(result, Err(EnforcementError::InvalidResponse)),
            6 => matches!(
                result,
                Err(EnforcementError::Provider(GitError::InvalidResponse))
            ),
            _ => matches!(
                result,
                Err(EnforcementError::Provider(GitError::ProviderUnavailable))
            ),
        });
    }
}
#[tokio::test]
async fn classic_protection_keeps_exact_app_and_admin_policy_and_never_hides_throttling() {
    let f = fixture().await;
    let value = json!({"enforce_admins":{"enabled":true},"required_pull_request_reviews":{"bypass_pull_request_allowances":{"users":[],"teams":[],"apps":[]}},
        "restrictions":{"users":[],"teams":[],"apps":[{"id":7}]},"required_status_checks":{"strict":true,"checks":[{"context":"specspace/review-policy","app_id":7}]},
        "allow_force_pushes":{"enabled":false},"allow_deletions":{"enabled":false}});
    f.state
        .rows
        .lock()
        .unwrap()
        .insert("/branches/main/protection".into(), (StatusCode::OK, value));
    let result = f.adapter.native_enforcement(&scope()).await.unwrap();
    let classic = result.classic.unwrap();
    assert!(classic.enforce_admins && classic.require_pr && classic.strict);
    assert_eq!(classic.pr_bypass_empty, Some(true));
    assert!(classic.push_apps == Some(vec![7]));
    assert!(!classic.other_push_actors);
    assert_eq!(classic.checks[0].app_id, Some(7));
    for mode in [8, 9] {
        f.state.mode.store(mode, Ordering::SeqCst);
        assert!(matches!(
            f.adapter.native_enforcement(&scope()).await,
            Err(EnforcementError::Provider(GitError::RateLimited { .. }))
        ));
    }
    f.state.mode.store(0, Ordering::SeqCst);
    for status in [StatusCode::NOT_FOUND, StatusCode::FORBIDDEN] {
        f.state
            .rows
            .lock()
            .unwrap()
            .insert("/branches/main/protection".into(), (status, json!({})));
        assert!(
            f.adapter
                .native_enforcement(&scope())
                .await
                .unwrap()
                .classic
                .is_none()
        );
    }
}

#[tokio::test]
async fn inherited_rules_are_read_through_the_bound_repo_without_following_provider_links() {
    let f = fixture().await;
    {
        let mut rows = f.state.rows.lock().unwrap();
        for row in rows
            .get_mut("/rules/branches/main?per_page=100&page=1")
            .unwrap()
            .1
            .as_array_mut()
            .unwrap()
        {
            row["ruleset_source_type"] = json!("Organization");
            row["ruleset_source"] = json!("synthetic");
        }
        for path in [
            "/rulesets/1?includes_parents=true",
            "/rulesets/2?includes_parents=true",
        ] {
            let v = &mut rows.get_mut(path).unwrap().1;
            v["source_type"] = json!("Organization");
            v["source"] = json!("synthetic");
            v["_links"] = json!({"self":{"href":"http://127.0.0.1:9/never-follow"}});
        }
    }
    assert_eq!(
        f.adapter
            .native_enforcement(&scope())
            .await
            .unwrap()
            .rulesets
            .len(),
        2
    );
}

#[test]
fn malformed_rule_parameters_and_oversized_collections_cannot_create_protection_facts() {
    for value in [
        rule("pull_request"),
        json!({"type":"pull_request","parameters":{"allowed_merge_methods":[]}}),
        json!({"type":"pull_request","parameters":{"allowed_merge_methods":["future-method"]}}),
        json!({"type":"required_status_checks","parameters":{"strict_required_status_checks_policy":"true","required_status_checks":[]}}),
        json!({"type":"required_status_checks","parameters":{"strict_required_status_checks_policy":true,"required_status_checks":[{"context":"ci","integration_id":7},{"context":"ci","integration_id":8}]}}),
        rule("update"),
    ] {
        assert!(parse::rule(&value).is_err());
    }
    assert!(matches!(
        parse::bypass(Some(&json!(vec![json!({}); MAX_NATIVE_RULES + 1]))),
        Err(EnforcementError::Incomplete)
    ));
}
