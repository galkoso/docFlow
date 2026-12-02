use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use specspace_git_adapter::webhooks::GitHubWebhookVerifier;
use specspace_infrastructure::github_webhooks::{PgGitHubWebhooks, WebhookAdmission};
pub(super) fn hint(id: Uuid) -> specspace_git_adapter::webhooks::VerifiedWebhook {
    let key = b"synthetic webhook wake secret";
    let body=br#"{"repository":{"id":42},"installation":{"id":7},"after":"9999999999999999999999999999999999999999"}"#;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(body);
    GitHubWebhookVerifier::new(key)
        .unwrap()
        .verify(
            &id.to_string(),
            "push",
            &format!("sha256={:x}", mac.finalize().into_bytes()),
            body,
        )
        .unwrap()
}
#[sqlx::test(migrations = "../../migrations")]
async fn a_signed_hint_wakes_a_scheduled_poll_but_only_provider_samples_change_refs(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    let before = state(&pool, proposal).await;
    let inbox = PgGitHubWebhooks::new(pool.clone());
    let hint = hint(Uuid::new_v4());
    assert_eq!(
        inbox.accept(&hint).await.unwrap(),
        WebhookAdmission::Accepted
    );
    assert_eq!(state(&pool, proposal).await, before);
    *refs.target.lock().unwrap() = VecDeque::from([Ok(sha(3))]);
    assert!(matches!(sync.run_once().await.unwrap(),W::Updated(p,_) if p==proposal));
    assert_eq!(state(&pool, proposal).await.1, "3".repeat(40));
    assert_eq!(
        inbox.accept(&hint).await.unwrap(),
        WebhookAdmission::Replayed
    );
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
}
#[sqlx::test(migrations = "../../migrations")]
async fn events_during_inflight_reads_survive_finish_and_coalesce_into_one_followup_observation(
    pool: PgPool,
) {
    let (_, _, _, proposal) = published(&pool).await;
    let refs = Refs::new(Ok(sha(1)), Ok(sha(2)));
    refs.blocked.store(true, Ordering::SeqCst);
    let sync = Arc::new(observer(&pool, proposal, refs.clone()).await);
    let task = tokio::spawn({
        let sync = sync.clone();
        async move { sync.run_once().await }
    });
    refs.started.notified().await;
    let inbox = PgGitHubWebhooks::new(pool.clone());
    for _ in 0..10 {
        assert_eq!(
            inbox.accept(&hint(Uuid::new_v4())).await.unwrap(),
            WebhookAdmission::Accepted
        );
    }
    refs.blocked.store(false, Ordering::SeqCst);
    refs.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::Unchanged(proposal));
    let (scheduled,wake):(i64,i64)=sqlx::query_as("SELECT q.wake_version,r.ref_wake_version FROM proposal_ref_poll q JOIN repositories r ON r.id=q.repository_id WHERE q.proposal_id=$1").bind(proposal).fetch_one(&pool).await.unwrap();
    assert_eq!((scheduled, wake), (0, 10));
    assert_eq!(sync.run_once().await.unwrap(), W::Unchanged(proposal));
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 4);
    assert_eq!(count(&pool, "proposal_ref_observations").await, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn a_webhook_wake_cannot_bypass_persistent_provider_cooldown(pool: PgPool) {
    let (_, _, _, proposal) = published(&pool).await;
    let refs = Refs::new(
        Ok(sha(1)),
        Err(GitError::RateLimited {
            retry_after_seconds: Some(17),
        }),
    );
    let sync = observer(&pool, proposal, refs.clone()).await;
    assert_eq!(sync.run_once().await.unwrap(), W::Deferred(proposal));
    assert_eq!(
        PgGitHubWebhooks::new(pool.clone())
            .accept(&hint(Uuid::new_v4()))
            .await
            .unwrap(),
        WebhookAdmission::Accepted
    );
    assert_eq!(sync.run_once().await.unwrap(), W::Idle);
    assert_eq!(refs.reads.load(Ordering::SeqCst), 1);
}
