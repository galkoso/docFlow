use super::*;
#[path = "workflow.rs"]
mod workflow;
use specspace_application::pr_lifecycle::PrLifecycleProviderFactory;
use specspace_git_adapter::pull_requests::{
    PullRequestError, PullRequestLifecycle, PullRequestLifecycleProvider, PullRequestScope,
};
use specspace_infrastructure::pr_lifecycle::{
    PrLifecycleError, PrLifecycleObserver, PrLifecycleWork as W,
};
#[sqlx::test(migrations = "../../migrations")]
async fn webhook_and_manual_requests_during_io_survive_and_coalesce_into_one_followup(
    pool: PgPool,
) {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use specspace_git_adapter::webhooks::GitHubWebhookVerifier;
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    provider.started.notified().await;
    specspace_infrastructure::ref_refresh::PgRefRefresh::new(pool.clone())
        .request(
            f.owner,
            f.proposal,
            &IdempotencyKey::parse("lifecycle-refresh").unwrap(),
        )
        .await
        .unwrap();
    let secret = b"synthetic lifecycle hint";
    let body = br#"{"repository":{"id":42},"installation":{"id":7}}"#;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
    mac.update(body);
    let hint = GitHubWebhookVerifier::new(secret)
        .unwrap()
        .verify(
            &Uuid::new_v4().to_string(),
            "pull_request",
            &format!("sha256={:x}", mac.finalize().into_bytes()),
            body,
        )
        .unwrap();
    specspace_infrastructure::github_webhooks::PgGitHubWebhooks::new(pool.clone())
        .accept(&hint)
        .await
        .unwrap();
    provider.blocked.store(false, Ordering::SeqCst);
    provider.release.notify_waiters();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        W::Observed(_, Some(_))
    ));
    let (wake, refresh): (i64, i64) = sqlx::query_as(
        "SELECT wake_version,refresh_version FROM proposal_pr_poll WHERE proposal_id=$1",
    )
    .bind(f.proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((wake, refresh), (0, 0));
    assert_eq!(
        worker.run_once().await.unwrap(),
        W::Observed(f.proposal, None)
    );
    assert_eq!(worker.run_once().await.unwrap(), W::Idle);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 4);
    assert_eq!(records(&pool).await, 1);
    let consumed:bool=sqlx::query_scalar("SELECT q.wake_version=r.ref_wake_version AND q.observed_refresh_version=(SELECT max(generation) FROM proposal_ref_refresh WHERE proposal_id=q.proposal_id) FROM proposal_pr_poll q JOIN repositories r ON r.id=q.repository_id WHERE q.proposal_id=$1").bind(f.proposal).fetch_one(&pool).await.unwrap();
    assert!(consumed);
}
#[sqlx::test(migrations = "../../migrations")]
async fn incomplete_publication_and_malformed_evidence_cannot_commit(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    provider.started.notified().await;
    let evidence = serde_json::json!({"state":"OPEN","draft":true,"head_sha":sha(1).as_str(),"target_sha":sha(2).as_str(),"merge_commit_sha":null,"main_sha":null,"closed_at":null,"merged_at":null});
    for (field, value) in [
        ("body", json!("untrusted private source")),
        ("head_sha", json!("invalid")),
        ("state", json!("UNKNOWN")),
        ("closed_at", json!("2026-12-02T00:00:00Z")),
    ] {
        let mut invalid = evidence.clone();
        invalid[field] = value;
        let valid: bool = sqlx::query_scalar("SELECT pr_lifecycle_evidence_valid($1)")
            .bind(invalid)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!valid, "{field}");
    }
    let (audit,event):(Uuid,Uuid)=sqlx::query_as("SELECT a.id,e.id FROM audit_events a CROSS JOIN outbox e WHERE a.organization_id=$1 AND e.organization_id=$1 LIMIT 1").bind(f.org).fetch_one(&pool).await.unwrap();
    let id = Uuid::new_v4();
    let fingerprint = "f".repeat(64);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO proposal_pr_observations(id,organization_id,proposal_id,repository_id,scope,worker,attempt,evidence,fingerprint,audit_id,event_id) SELECT $1,organization_id,proposal_id,repository_id,scope,worker,attempt,$2,$3,$4,$5 FROM proposal_pr_poll WHERE proposal_id=$6")
        .bind(id).bind(evidence).bind(&fingerprint).bind(audit).bind(event).bind(f.proposal).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE proposal_pr_poll SET worker=NULL,leased_until=NULL,last_observation=$2,fingerprint=$3,reason='OBSERVED',checked_at=clock_timestamp(),observed_refresh_version=refresh_version WHERE proposal_id=$1").bind(f.proposal).bind(id).bind(&fingerprint).execute(&mut *tx).await.unwrap();
    let error = tx.commit().await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("exact completed poll, audit and event"),
        "{error}"
    );
    assert_eq!(records(&pool).await, 0);
    provider.blocked.store(false, Ordering::SeqCst);
    provider.release.notify_waiters();
    assert!(matches!(
        task.await.unwrap().unwrap(),
        W::Observed(_, Some(_))
    ));
}
#[sqlx::test(migrations = "../../migrations")]
async fn observation_deadline_defers_without_detached_io_or_late_publication(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    assert_eq!(worker.run_once().await.unwrap(), W::Deferred(f.proposal));
    assert_eq!(records(&pool).await, 0);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 1);
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM proposal_pr_poll WHERE proposal_id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reason, "TIMED_OUT");
    provider.blocked.store(false, Ordering::SeqCst);
    provider.release.notify_waiters();
    due(&pool, f.proposal).await;
    worker.run_once().await.unwrap();
    assert_eq!(records(&pool).await, 1);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 3);
}
struct Provider {
    mode: AtomicUsize,
    reads: AtomicUsize,
    blocked: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl PullRequestLifecycleProvider for Provider {
    async fn pull_request_lifecycle(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError> {
        assert_eq!(scope.repository_id(), 42);
        assert_eq!(scope.branch().as_str(), "change/review-scope");
        assert_eq!(number.get(), 9);
        let read = self.reads.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        if self.blocked.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        let mode = self.mode.load(Ordering::SeqCst);
        if mode == 4 {
            return Err(PullRequestError::NotFound);
        }
        if mode == 6 {
            return Err(PullRequestError::Provider(GitError::RateLimited {
                retry_after_seconds: Some(17),
            }));
        }
        let merged = matches!(mode, 2 | 3 | 12);
        let closed = mode == 1 || merged || mode == 5 && !read.is_multiple_of(2);
        Ok(PullRequestLifecycle {
            id: if mode == 7 { 78 } else { 77 },
            node_id: if mode == 9 {
                "OTHER"
            } else {
                "PR_SYNTHETIC_9+/="
            }
            .into(),
            number: PullRequestNumber::new(if mode == 11 { 8 } else { 9 }).unwrap(),
            repository_id: if mode == 10 { 43 } else { 42 },
            branch: scope.branch().clone(),
            head: sha(1),
            target: sha(2),
            state: if merged {
                PullRequestState::Merged
            } else if closed {
                PullRequestState::Closed
            } else {
                PullRequestState::Open
            },
            draft: !merged && mode != 13,
            url: "https://github.com/synthetic/specs/pull/9".into(),
            closed_at: closed.then(|| "2026-12-02T00:00:00Z".parse().unwrap()),
            merged_at: merged.then(|| "2026-12-02T00:00:00Z".parse().unwrap()),
            merge_commit: if merged && mode != 12 {
                Some(sha(if mode == 3 { 4 } else { 2 }))
            } else {
                None
            },
        })
    }
}
struct LifecycleFactory {
    repository: Uuid,
    provider: Arc<Provider>,
}
#[async_trait]
impl PrLifecycleProviderFactory for LifecycleFactory {
    async fn pr_lifecycle_provider_bound(
        &self,
        b: &RepositoryBinding,
    ) -> Result<
        Arc<dyn PullRequestLifecycleProvider>,
        specspace_application::pr_sync::PrProviderError,
    > {
        assert_eq!(b.repository, self.repository);
        assert_eq!((b.remote_id, b.installation_id), (42, 7));
        Ok(self.provider.clone())
    }
}
struct GitView {
    source: Arc<Source>,
    mode: AtomicUsize,
    reads: AtomicUsize,
}
#[async_trait]
impl GitProvider for GitView {
    async fn main_head(&self) -> Result<CommitSha, GitError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.source.main_head().await
    }
    async fn is_ancestor(&self, a: &CommitSha, d: &CommitSha) -> Result<bool, GitError> {
        let result = self.source.is_ancestor(a, d).await;
        match self.mode.load(Ordering::SeqCst) {
            1 => {
                self.source.target.store(3, Ordering::SeqCst);
            }
            2 => {
                return Err(GitError::RateLimited {
                    retry_after_seconds: Some(23),
                });
            }
            _ => {}
        }
        result
    }
    async fn branch_head(&self, _: &BranchName) -> Result<CommitSha, GitError> {
        panic!("only main reachability is read")
    }
    async fn create_branch(&self, _: &BranchName, _: &CommitSha) -> Result<CommitSha, GitError> {
        panic!("no provider writes")
    }
    async fn commit(&self, _: CommitRequest<'_>) -> Result<CommitSha, GitError> {
        panic!("no provider writes")
    }
    async fn read_text(&self, _: &CommitSha, _: &RepositoryPath) -> Result<String, GitError> {
        panic!("no content reads")
    }
    async fn read_bytes(
        &self,
        _: &CommitSha,
        _: &RepositoryPath,
        _: usize,
    ) -> Result<Vec<u8>, GitError> {
        panic!("no content reads")
    }
    async fn list_files(&self, _: &CommitSha) -> Result<Vec<FileEntry>, GitError> {
        panic!("no content reads")
    }
    async fn commit_metadata(&self, _: &CommitSha) -> Result<CommitMetadata, GitError> {
        panic!("no metadata reads")
    }
    async fn commit_receipt(&self, _: &CommitSha) -> Result<CommitReceipt, GitError> {
        panic!("no merge receipts inferred")
    }
    async fn merge_into_branch(
        &self,
        _: Uuid,
        _: Uuid,
        _: &BranchName,
        _: &CommitSha,
        _: &CommitSha,
    ) -> Result<specspace_git_adapter::MergeIntoBranchResult, GitError> {
        Err(GitError::ProviderRejected)
    }
    async fn merge_base(&self, _: &CommitSha, _: &CommitSha) -> Result<CommitSha, GitError> {
        panic!("no diff-base inference")
    }
}
struct GitFactory {
    repository: Uuid,
    git: Arc<GitView>,
}
#[async_trait]
impl BoundProviderFactory for GitFactory {
    async fn provider_bound(
        &self,
        b: &RepositoryBinding,
    ) -> Result<Arc<dyn GitProvider>, ComparisonReadError> {
        assert_eq!(b.repository, self.repository);
        assert_eq!((b.remote_id, b.installation_id), (42, 7));
        Ok(self.git.clone())
    }
}
async fn setup_observer(
    pool: &PgPool,
    bound: bool,
) -> (
    Fixture,
    Arc<Provider>,
    Arc<GitView>,
    Arc<PrLifecycleObserver>,
) {
    let (f, source, _, event) = publication(pool).await;
    if bound {
        let store = PgPrSync::new(pool.clone());
        store
            .reserve(f.owner, f.proposal, event, &site())
            .await
            .unwrap();
        let lease = store.claim(Uuid::new_v4(), 60).await.unwrap().unwrap();
        store.start_write(&lease, &[]).await.unwrap();
        store.complete(&lease, &observed(&lease)).await.unwrap();
    }
    let provider = Arc::new(Provider {
        mode: AtomicUsize::new(0),
        reads: AtomicUsize::new(0),
        blocked: AtomicBool::new(false),
        started: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let git = Arc::new(GitView {
        source,
        mode: AtomicUsize::new(0),
        reads: AtomicUsize::new(0),
    });
    let worker = Arc::new(PrLifecycleObserver::new(
        pool.clone(),
        Arc::new(LifecycleFactory {
            repository: f.repository,
            provider: provider.clone(),
        }),
        Arc::new(GitFactory {
            repository: f.repository,
            git: git.clone(),
        }),
    ));
    (f, provider, git, worker)
}
async fn due(pool: &PgPool, proposal: Uuid) {
    sqlx::query("UPDATE proposal_pr_poll SET next_at=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(proposal).execute(pool).await.unwrap();
}
async fn records(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM proposal_pr_observations")
        .fetch_one(pool)
        .await
        .unwrap()
}
async fn latest(pool: &PgPool, p: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT o.evidence FROM proposal_pr_poll q JOIN proposal_pr_observations o ON o.id=q.last_observation WHERE q.proposal_id=$1").bind(p).fetch_one(pool).await.unwrap()
}

#[sqlx::test(migrations = "../../migrations")]
async fn unbound_proposals_are_idle_without_provider_access(pool: PgPool) {
    let (_, provider, git, worker) = setup_observer(&pool, false).await;
    assert_eq!(worker.run_once().await.unwrap(), W::Idle);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 0);
    assert_eq!(git.reads.load(Ordering::SeqCst), 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn stable_open_closed_and_missing_facts_are_durable_private_and_do_not_change_workflow(
    pool: PgPool,
) {
    let (f, provider, git, worker) = setup_observer(&pool, true).await;
    let before: (String, i64, Option<Uuid>) =
        sqlx::query_as("SELECT state,version,active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    for (mode, state) in [(0, "OPEN"), (1, "CLOSED"), (4, "MISSING")] {
        provider.mode.store(mode, Ordering::SeqCst);
        due(&pool, f.proposal).await;
        assert!(matches!(worker.run_once().await.unwrap(),W::Observed(p,Some(_)) if p==f.proposal));
        assert_eq!(latest(&pool, f.proposal).await["state"], state);
    }
    assert_eq!(records(&pool).await, 3);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 6);
    assert_eq!(git.reads.load(Ordering::SeqCst), 0);
    let after: (String, i64, Option<Uuid>) =
        sqlx::query_as("SELECT state,version,active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(before, after);
    let (audits,events):(i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM audit_events WHERE action='PR_LIFECYCLE_OBSERVED' AND actor_id IS NULL AND operation_id IS NULL),(SELECT count(*) FROM outbox WHERE event_type='PR_LIFECYCLE_OBSERVED')").fetch_one(&pool).await.unwrap();
    assert_eq!((audits, events), (3, 3));
    let serialized = latest(&pool, f.proposal).await.to_string();
    assert!(
        !serialized.contains("body")
            && !serialized.contains("title")
            && !serialized.contains("url")
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn merged_facts_require_current_main_reachability_not_head_ancestry_or_site_approval(
    pool: PgPool,
) {
    let (f, provider, git, worker) = setup_observer(&pool, true).await;
    provider.mode.store(2, Ordering::SeqCst);
    worker.run_once().await.unwrap();
    let first = latest(&pool, f.proposal).await;
    assert_eq!(first["state"], "MERGED");
    assert_eq!(first["main_sha"], sha(2).as_str());
    assert_eq!(first["merge_commit_sha"], sha(2).as_str());
    assert!(!git.source.is_ancestor(&sha(1), &sha(2)).await.unwrap());
    provider.mode.store(3, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    worker.run_once().await.unwrap();
    assert_eq!(
        latest(&pool, f.proposal).await["state"],
        "MERGE_UNCONFIRMED"
    );
    let state: String = sqlx::query_scalar("SELECT state FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(state, "MERGED");
    assert_eq!(git.reads.load(Ordering::SeqCst), 4);
}
#[sqlx::test(migrations = "../../migrations")]
async fn moving_pr_main_malformed_and_wrong_identity_samples_cannot_publish(pool: PgPool) {
    let (f, provider, git, worker) = setup_observer(&pool, true).await;
    for mode in [5, 7, 9, 10, 11, 12] {
        provider.reads.store(0, Ordering::SeqCst);
        provider.mode.store(mode, Ordering::SeqCst);
        due(&pool, f.proposal).await;
        assert_eq!(worker.run_once().await.unwrap(), W::Deferred(f.proposal));
        assert_eq!(records(&pool).await, 0);
    }
    provider.mode.store(2, Ordering::SeqCst);
    git.mode.store(1, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    assert_eq!(worker.run_once().await.unwrap(), W::Deferred(f.proposal));
    assert_eq!(records(&pool).await, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn provider_and_git_throttle_share_durable_connection_cooldown(pool: PgPool) {
    let (f, provider, git, worker) = setup_observer(&pool, true).await;
    provider.mode.store(6, Ordering::SeqCst);
    assert_eq!(worker.run_once().await.unwrap(), W::Deferred(f.proposal));
    due(&pool, f.proposal).await;
    assert_eq!(worker.run_once().await.unwrap(), W::Idle);
    assert_eq!(provider.reads.load(Ordering::SeqCst), 1);
    sqlx::query(
        "UPDATE official_review_backoff SET until_at=clock_timestamp()-interval '1 second'",
    )
    .execute(&pool)
    .await
    .unwrap();
    provider.mode.store(2, Ordering::SeqCst);
    git.mode.store(2, Ordering::SeqCst);
    assert_eq!(worker.run_once().await.unwrap(), W::Deferred(f.proposal));
    due(&pool, f.proposal).await;
    assert_eq!(worker.run_once().await.unwrap(), W::Idle);
    assert_eq!(records(&pool).await, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn unchanged_facts_coalesce_but_new_proposal_context_gets_fresh_evidence(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    worker.run_once().await.unwrap();
    assert_eq!(worker.run_once().await.unwrap(), W::Idle);
    due(&pool, f.proposal).await;
    assert_eq!(
        worker.run_once().await.unwrap(),
        W::Observed(f.proposal, None)
    );
    assert_eq!(records(&pool).await, 1);
    sqlx::query("UPDATE proposals SET version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        worker.run_once().await.unwrap(),
        W::Observed(_, Some(_))
    ));
    assert_eq!(records(&pool).await, 2);
    provider.mode.store(13, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    assert!(matches!(
        worker.run_once().await.unwrap(),
        W::Observed(_, Some(_))
    ));
    assert_eq!(records(&pool).await, 3);
    assert_eq!(latest(&pool, f.proposal).await["draft"], false);
    for state in ["CLOSED", "MERGED"] {
        sqlx::query("UPDATE proposals SET state=$2,version=version+1 WHERE id=$1")
            .bind(f.proposal)
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            worker.run_once().await.unwrap(),
            W::Observed(_, Some(_))
        ));
        let stored: String = sqlx::query_scalar("SELECT state FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, state);
    }
    assert_eq!(records(&pool).await, 5);
}
#[sqlx::test(migrations = "../../migrations")]
async fn connection_edit_restore_and_concurrent_edits_supersede_inflight_reads(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    provider.started.notified().await;
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=$1")
        .bind(f.repository)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=$1")
        .bind(f.repository)
        .execute(&pool)
        .await
        .unwrap();
    provider.blocked.store(false, Ordering::SeqCst);
    provider.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::Superseded(f.proposal));
    assert_eq!(records(&pool).await, 0);
    provider.started.notified().await;
    provider.blocked.store(true, Ordering::SeqCst);
    due(&pool, f.proposal).await;
    let edited = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    provider.started.notified().await;
    sqlx::query("UPDATE proposals SET version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    provider.blocked.store(false, Ordering::SeqCst);
    provider.release.notify_waiters();
    assert_eq!(edited.await.unwrap().unwrap(), W::Superseded(f.proposal));
    assert_eq!(records(&pool).await, 0);
    due(&pool, f.proposal).await;
    assert!(matches!(
        worker.run_once().await.unwrap(),
        W::Observed(_, Some(_))
    ));
}
#[sqlx::test(migrations = "../../migrations")]
async fn expired_worker_cannot_publish_after_same_observer_reclaim(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let task = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run_once().await }
    });
    provider.started.notified().await;
    sqlx::query("UPDATE proposal_pr_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(f.proposal).execute(&pool).await.unwrap();
    provider.blocked.store(false, Ordering::SeqCst);
    assert!(matches!(
        worker.run_once().await.unwrap(),
        W::Observed(_, Some(_))
    ));
    provider.release.notify_waiters();
    assert_eq!(task.await.unwrap().unwrap(), W::LeaseLost(f.proposal));
    assert_eq!(records(&pool).await, 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn audit_failure_rolls_back_all_evidence_and_expired_retry_succeeds(pool: PgPool) {
    let (f, _, _, worker) = setup_observer(&pool, true).await;
    sqlx::raw_sql("CREATE FUNCTION deny_pr_lifecycle() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.action='PR_LIFECYCLE_OBSERVED' THEN RAISE EXCEPTION 'synthetic failure'; END IF; RETURN NEW; END $$; CREATE TRIGGER deny_pr_lifecycle BEFORE INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION deny_pr_lifecycle();").execute(&pool).await.unwrap();
    assert_eq!(worker.run_once().await, Err(PrLifecycleError::Unavailable));
    assert_eq!(records(&pool).await, 0);
    sqlx::query("DROP TRIGGER deny_pr_lifecycle ON audit_events")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE proposal_pr_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(f.proposal).execute(&pool).await.unwrap();
    worker.run_once().await.unwrap();
    assert_eq!(records(&pool).await, 1);
    for query in [
        "UPDATE proposal_pr_observations SET evidence='{}'",
        "DELETE FROM proposal_pr_observations",
        "TRUNCATE proposal_pr_observations",
        "UPDATE outbox SET payload='{}' WHERE event_type='PR_LIFECYCLE_OBSERVED'",
    ] {
        assert!(sqlx::query(query).execute(&pool).await.is_err());
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn shutdown_cancels_provider_io_and_restart_observes_after_lease_expiry(pool: PgPool) {
    let (f, provider, _, worker) = setup_observer(&pool, true).await;
    provider.blocked.store(true, Ordering::SeqCst);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn({
        let worker = worker.clone();
        async move { worker.run(stopped).await }
    });
    provider.started.notified().await;
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(records(&pool).await, 0);
    provider.blocked.store(false, Ordering::SeqCst);
    sqlx::query("UPDATE proposal_pr_poll SET leased_until=clock_timestamp()-interval '1 second' WHERE proposal_id=$1").bind(f.proposal).execute(&pool).await.unwrap();
    worker.run_once().await.unwrap();
    assert_eq!(records(&pool).await, 1);
}
