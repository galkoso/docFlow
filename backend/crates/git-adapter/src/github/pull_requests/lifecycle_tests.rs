use super::*;
use crate::pull_requests::{PullRequestLifecycleProvider, PullRequestRepositoryScope};
use std::sync::atomic::Ordering;

fn lifecycle_row() -> Value {
    let mut value = row(7);
    value["closed_at"] = Value::Null;
    value["merged"] = json!(false);
    value["merge_commit_sha"] = json!("3".repeat(40));
    value.as_object_mut().unwrap().remove("title");
    value.as_object_mut().unwrap().remove("body");
    value
}
#[tokio::test]
async fn lifecycle_errors_preserve_throttle_missing_and_binding_semantics_without_writes() {
    let f = fixture().await;
    *f.state.row.lock().unwrap() = lifecycle_row();
    let number = PullRequestNumber::new(7).unwrap();
    f.state.mode.store(1, Ordering::SeqCst);
    let other = PullRequestScope::new(99, scope().branch().clone()).unwrap();
    assert!(matches!(
        f.adapter.pull_request_lifecycle(&other, number).await,
        Err(PullRequestError::InvalidInput)
    ));
    assert!(matches!(
        f.adapter.pull_request_lifecycle(&scope(), number).await,
        Err(PullRequestError::Provider(GitError::RateLimited {
            retry_after_seconds: Some(13)
        }))
    ));
    f.state.mode.store(3, Ordering::SeqCst);
    assert!(matches!(
        f.adapter.pull_request_lifecycle(&scope(), number).await,
        Err(PullRequestError::NotFound)
    ));
    for mode in [2, 5, 6, 14] {
        f.state.mode.store(mode, Ordering::SeqCst);
        assert!(
            f.adapter
                .pull_request_lifecycle(&scope(), number)
                .await
                .is_err()
        );
    }
    f.state.mode.store(0, Ordering::SeqCst);
    f.state.row.lock().unwrap()["closed_at"] = json!("2026-12-02T00:00:00Z");
    assert!(matches!(
        f.adapter.pull_request_lifecycle(&scope(), number).await,
        Err(PullRequestError::InvalidResponse)
    ));
    assert!(f.state.writes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn lifecycle_reads_are_metadata_only_and_test_merge_candidates_never_become_merge_evidence() {
    let f = fixture().await;
    *f.state.row.lock().unwrap() = lifecycle_row();
    let number = PullRequestNumber::new(7).unwrap();
    let open = f
        .adapter
        .pull_request_lifecycle(&scope(), number)
        .await
        .unwrap();
    assert_eq!(
        (open.id, open.repository_id, open.number.get()),
        (107, 42, 7)
    );
    assert_eq!(open.node_id, "PR_SYNTHETIC_7");
    assert_eq!(open.branch, scope().branch().clone());
    assert_eq!(open.head.as_str(), HEAD);
    assert_eq!(open.target.as_str(), BASE);
    assert_eq!(open.state, PullRequestState::Open);
    assert!(open.merge_commit.is_none());
    assert!(open.closed_at.is_none() && open.merged_at.is_none());
    {
        let mut value = f.state.row.lock().unwrap();
        value["state"] = json!("closed");
        value["closed_at"] = json!("2026-12-02T00:00:00Z");
        value["title"] = json!({"ignored":"private metadata"});
        value["body"] = json!(["not returned"]);
    }
    let closed = f
        .adapter
        .pull_request_lifecycle(&scope(), number)
        .await
        .unwrap();
    assert_eq!(closed.state, PullRequestState::Closed);
    assert!(closed.merge_commit.is_none());
    assert!(closed.closed_at.is_some() && closed.merged_at.is_none());
    {
        let mut value = f.state.row.lock().unwrap();
        value["merged"] = json!(true);
        value["merged_at"] = json!("2026-12-02T00:00:00Z");
        value["merge_commit_sha"] = json!("4".repeat(40));
    }
    let merged = f
        .adapter
        .pull_request_lifecycle(&scope(), number)
        .await
        .unwrap();
    assert_eq!(merged.state, PullRequestState::Merged);
    assert_eq!(merged.merge_commit.unwrap().as_str(), "4".repeat(40));
    assert!(merged.merged_at.is_some());
    assert_eq!(merged.url, "https://github.com/synthetic/specs/pull/7");
    assert!(f.state.writes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn repository_bound_lifecycle_lookup_verifies_merge_without_a_client_branch_claim() {
    let f = fixture().await;
    let number = PullRequestNumber::new(7).unwrap();
    let wrong = PullRequestRepositoryScope::new(99).unwrap();
    assert!(matches!(
        f.adapter
            .pull_request_lifecycle_in_repository(&wrong, number)
            .await,
        Err(PullRequestError::InvalidInput)
    ));
    let scope = PullRequestRepositoryScope::new(42).unwrap();
    let mut row = lifecycle_row();
    row["state"] = json!("closed");
    row["closed_at"] = json!("2026-12-02T00:00:00Z");
    row["merged_at"] = json!("2026-12-02T00:00:00Z");
    row["merged"] = json!(true);
    row["merge_commit_sha"] = json!("4".repeat(40));
    *f.state.row.lock().unwrap() = row;
    let merged = f
        .adapter
        .pull_request_lifecycle_in_repository(&scope, number)
        .await
        .unwrap();
    assert_eq!(merged.state, PullRequestState::Merged);
    assert_eq!(merged.merge_commit.unwrap().as_str(), "4".repeat(40));
    assert_eq!(merged.url, "https://github.com/synthetic/specs/pull/7");
    assert!(f.state.writes.lock().unwrap().is_empty());
}
#[tokio::test]
async fn lifecycle_rejects_missing_or_inconsistent_merge_closure_and_identity_fields() {
    let f = fixture().await;
    let number = PullRequestNumber::new(7).unwrap();
    let mut merged = lifecycle_row();
    merged["state"] = json!("closed");
    merged["closed_at"] = json!("2026-12-02T00:00:00Z");
    merged["merged_at"] = json!("2026-12-02T00:00:00Z");
    merged["merged"] = json!(true);
    for (pointer, replacement) in [
        ("/merge_commit_sha", Value::Null),
        ("/merge_commit_sha", json!("invalid")),
        ("/closed_at", Value::Null),
        ("/closed_at", json!("not a timestamp")),
        ("/closed_at", json!(1)),
        ("/merged", json!(false)),
        ("/merged", Value::Null),
        ("/merged_at", Value::Null),
        ("/merged_at", json!("bad")),
        ("/state", json!("open")),
        ("/state", json!("merged")),
        ("/number", json!(8)),
        ("/head/repo/id", json!(43)),
        ("/base/repo/full_name", json!("other/repository")),
        ("/base/ref", json!("other")),
        ("/head/ref", json!("change/other")),
        ("/html_url", json!("https://untrusted.example/pull/7")),
    ] {
        let mut value = merged.clone();
        *value.pointer_mut(pointer).unwrap() = replacement;
        *f.state.row.lock().unwrap() = value;
        assert!(
            matches!(
                f.adapter.pull_request_lifecycle(&scope(), number).await,
                Err(PullRequestError::InvalidResponse)
            ),
            "{pointer}"
        );
    }

    for field in ["merged", "merged_at", "closed_at", "merge_commit_sha"] {
        let mut value = merged.clone();
        value.as_object_mut().unwrap().remove(field);
        *f.state.row.lock().unwrap() = value;
        assert!(matches!(
            f.adapter.pull_request_lifecycle(&scope(), number).await,
            Err(PullRequestError::InvalidResponse)
        ));
    }
}
