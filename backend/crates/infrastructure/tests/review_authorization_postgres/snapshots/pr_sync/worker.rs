use super::*;
use specspace_application::pr_sync::{PrProviderError, PrProviderFactory, PrSyncIntent};
use specspace_application::{
    discussion::{OpenThreadRequest, ThreadOrigin},
    pr_conversations::PrConversationProviderFactory,
};
use specspace_git_adapter::pull_requests::{
    PullRequest, PullRequestComment, PullRequestCommentContent, PullRequestCommentListing,
    PullRequestContent, PullRequestConversationProvider, PullRequestError, PullRequestListing,
    PullRequestNumber, PullRequestPage, PullRequestProvider, PullRequestScope, PullRequestState,
};
use specspace_infrastructure::{
    discussion_provider_sync::{DiscussionProviderSync, DiscussionProviderSyncWork},
    discussions::PgDiscussions,
    pr_sync::PrSyncResolution,
    pr_sync_worker::{PrSyncWork, PrSyncWorker},
    provider_conversation_sync::{ProviderConversationSync, ProviderConversationSyncWork},
};

fn copy(pr: &PullRequest) -> PullRequest {
    PullRequest {
        id: pr.id,
        node_id: pr.node_id.clone(),
        number: pr.number,
        repository_id: pr.repository_id,
        branch: pr.branch.clone(),
        head: pr.head.clone(),
        target: pr.target.clone(),
        state: pr.state,
        draft: pr.draft,
        mergeable: pr.mergeable,
        title: pr.title.clone(),
        body: pr.body.clone(),
        url: pr.url.clone(),
    }
}
fn record(intent: &PrSyncIntent) -> PullRequest {
    let s = intent.source();
    PullRequest {
        id: 77,
        node_id: "PR_SYNTHETIC_9".into(),
        number: PullRequestNumber::new(9).unwrap(),
        repository_id: s.repository.remote_id,
        branch: s.branch.clone(),
        head: s.head.clone(),
        target: s.target.clone(),
        state: PullRequestState::Open,
        draft: true,
        mergeable: None,
        title: intent.content().title().into(),
        body: intent.content().body().into(),
        url: "https://github.com/synthetic/specs/pull/9".into(),
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn saved_review_publication_dispatches_and_synchronizes_a_draft_without_manual_admission(
    pool: PgPool,
) {
    let (f, source, snapshot, event) = publication(&pool).await;
    let journal = Arc::new(PgPrSync::new(pool.clone()));
    let dispatch =
        specspace_infrastructure::pr_sync::PrSyncDispatcher::new(journal.clone(), site());
    let specspace_infrastructure::pr_sync::PrDispatchWork::Enqueued(e, job) =
        dispatch.run_once().await.unwrap()
    else {
        panic!("expected automatic admission");
    };
    assert_eq!(e, event);
    let prs = Arc::new(Provider::new(pool.clone()));
    let factory = Arc::new(WorkerFactory {
        source,
        prs: prs.clone(),
        repository: f.repository,
    });
    let worker =
        PrSyncWorker::new(journal, factory.clone(), factory, Duration::from_secs(30)).unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(job, PrSyncResolution::Synced)
    );
    assert_eq!(
        (
            prs.creates.load(Ordering::SeqCst),
            prs.updates.load(Ordering::SeqCst)
        ),
        (1, 0)
    );
    assert_eq!(receipts(&pool).await, (1, 1, 1));
    let current: (String, Option<Uuid>) =
        sqlx::query_as("SELECT state,active_review_snapshot_id FROM proposals WHERE id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(current, ("IN_REVIEW".into(), Some(snapshot.snapshot_id)));
}

struct ConversationProvider {
    comments: Mutex<Vec<PullRequestComment>>,
    fail_writes: AtomicUsize,
}
#[async_trait]
impl PullRequestConversationProvider for ConversationProvider {
    async fn pull_request_comments(
        &self,
        _: &PullRequestScope,
        _: PullRequestNumber,
        _: PullRequestPage,
    ) -> Result<PullRequestCommentListing, PullRequestError> {
        Ok(PullRequestCommentListing {
            items: self
                .comments
                .lock()
                .unwrap()
                .iter()
                .map(copy_comment)
                .collect(),
            next: None,
        })
    }
    async fn create_pull_request_comment(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        content: &PullRequestCommentContent,
    ) -> Result<PullRequestComment, PullRequestError> {
        if self
            .fail_writes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                if remaining > 0 {
                    Some(remaining - 1)
                } else {
                    None
                }
            })
            .is_ok()
        {
            return Err(PullRequestError::Provider(GitError::ProviderUnavailable));
        }
        assert_eq!(scope.repository_id(), 42);
        assert_eq!(scope.branch().as_str(), "change/review-scope");
        assert_eq!(number.get(), 9);
        let now = chrono::Utc::now();
        let comment = PullRequestComment {
            id: 501,
            node_id: "ISSUE_COMMENT_501".into(),
            author: "specspace[bot]".into(),
            body: format!("{}\n\n{}", content.body(), content.marker()),
            created_at: now,
            updated_at: now,
        };
        self.comments.lock().unwrap().push(copy_comment(&comment));
        Ok(comment)
    }
}
fn copy_comment(comment: &PullRequestComment) -> PullRequestComment {
    PullRequestComment {
        id: comment.id,
        node_id: comment.node_id.clone(),
        author: comment.author.clone(),
        body: comment.body.clone(),
        created_at: comment.created_at,
        updated_at: comment.updated_at,
    }
}
struct ConversationFactory {
    repository: Uuid,
    provider: Arc<ConversationProvider>,
}
#[async_trait]
impl PrConversationProviderFactory for ConversationFactory {
    async fn pr_conversation_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestConversationProvider>, PrProviderError> {
        assert_eq!(binding.repository, self.repository);
        assert_eq!((binding.remote_id, binding.installation_id), (42, 7));
        Ok(self.provider.clone())
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn discussion_provider_dispatch_delivers_once_and_audits_the_exact_comment(pool: PgPool) {
    let (f, source, _, _event) = publication(&pool).await;
    let journal = Arc::new(PgPrSync::new(pool.clone()));
    let dispatch =
        specspace_infrastructure::pr_sync::PrSyncDispatcher::new(journal.clone(), site());
    let specspace_infrastructure::pr_sync::PrDispatchWork::Enqueued(_, job) =
        dispatch.run_once().await.unwrap()
    else {
        panic!("expected publication dispatch");
    };
    let prs = Arc::new(Provider::new(pool.clone()));
    let factory = Arc::new(WorkerFactory {
        source,
        prs: prs.clone(),
        repository: f.repository,
    });
    let worker =
        PrSyncWorker::new(journal, factory.clone(), factory, Duration::from_secs(30)).unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(job, PrSyncResolution::Synced)
    );

    let version: i64 = sqlx::query_scalar("SELECT version FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    let store = PgDiscussions::new(pool.clone());
    let body = "Site authored comment with exact text 🦀";
    let opened = store
        .admit_open(
            f.owner,
            f.proposal,
            OpenThreadRequest {
                request_id: Uuid::new_v4(),
                origin: ThreadOrigin::Proposal {
                    expected_proposal_version: version,
                },
                blocking: false,
                body: body.into(),
            },
        )
        .await
        .unwrap();
    let specspace_infrastructure::discussions::OpenAdmissionResult::Ready(admission) = opened
    else {
        panic!("expected discussion admission");
    };
    let thread = store.complete_open(&admission, None).await.unwrap();

    let provider = Arc::new(ConversationProvider {
        comments: Mutex::new(vec![]),
        fail_writes: AtomicUsize::new(0),
    });
    let conversation_factory = Arc::new(ConversationFactory {
        repository: f.repository,
        provider: provider.clone(),
    });
    let sync = DiscussionProviderSync::new(pool.clone(), conversation_factory);
    let provider_event: Uuid =
        sqlx::query_scalar("SELECT event_id FROM discussion_revisions WHERE id=$1")
            .bind(thread.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        sync.run_once().await.unwrap(),
        DiscussionProviderSyncWork::Delivered(provider_event)
    );
    assert_eq!(provider.comments.lock().unwrap().len(), 1);
    assert_eq!(
        provider.comments.lock().unwrap()[0].body,
        format!("{body}\n\n<!-- specspace-outbox:{provider_event} -->")
    );
    let status: (String, String, Option<i64>) = sqlx::query_as("SELECT state,reason,provider_comment_id FROM discussion_provider_dispatch WHERE event_id=$1")
        .bind(provider_event).fetch_one(&pool).await.unwrap();
    assert_eq!(status, ("DELIVERED".into(), "DELIVERED".into(), Some(501)));
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='DISCUSSION_PROVIDER_DELIVERED' AND entity_id=$1")
        .bind(thread.thread_id).fetch_one(&pool).await.unwrap();
    assert_eq!(audit, 1);
    assert_eq!(
        sync.run_once().await.unwrap(),
        DiscussionProviderSyncWork::Idle
    );
    assert_eq!(provider.comments.lock().unwrap().len(), 1);
    let reviews: i64 =
        sqlx::query_scalar("SELECT count(*) FROM official_reviews WHERE proposal_id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reviews, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn failed_site_comment_delivery_is_visible_and_author_can_request_audited_retry(
    pool: PgPool,
) {
    let (f, source, _, _) = publication(&pool).await;
    let journal = Arc::new(PgPrSync::new(pool.clone()));
    let dispatcher =
        specspace_infrastructure::pr_sync::PrSyncDispatcher::new(journal.clone(), site());
    let specspace_infrastructure::pr_sync::PrDispatchWork::Enqueued(_, job) =
        dispatcher.run_once().await.unwrap()
    else {
        panic!("expected publication dispatch");
    };
    let prs = Arc::new(Provider::new(pool.clone()));
    let factory = Arc::new(WorkerFactory {
        source,
        prs: prs.clone(),
        repository: f.repository,
    });
    let worker =
        PrSyncWorker::new(journal, factory.clone(), factory, Duration::from_secs(30)).unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(job, PrSyncResolution::Synced)
    );

    let version: i64 = sqlx::query_scalar("SELECT version FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
    let store = PgDiscussions::new(pool.clone());
    let admitted = store
        .admit_open(
            f.owner,
            f.proposal,
            OpenThreadRequest {
                request_id: Uuid::new_v4(),
                origin: ThreadOrigin::Proposal {
                    expected_proposal_version: version,
                },
                blocking: false,
                body: "Retryable site comment".into(),
            },
        )
        .await
        .unwrap();
    let specspace_infrastructure::discussions::OpenAdmissionResult::Ready(admission) = admitted
    else {
        panic!("expected admission");
    };
    let thread = store.complete_open(&admission, None).await.unwrap();
    let comment_id = thread.comment_id.unwrap();
    let provider = Arc::new(ConversationProvider {
        comments: Mutex::new(vec![]),
        fail_writes: AtomicUsize::new(1),
    });
    let conversation_factory = Arc::new(ConversationFactory {
        repository: f.repository,
        provider: provider.clone(),
    });
    let sync = DiscussionProviderSync::new(pool.clone(), conversation_factory);
    let event: Uuid = sqlx::query_scalar("SELECT event_id FROM discussion_revisions WHERE id=$1")
        .bind(thread.id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(
        sync.run_once().await.unwrap(),
        DiscussionProviderSyncWork::Deferred(event)
    );
    let page = store
        .comments(f.owner, f.proposal, thread.thread_id, None, None)
        .await
        .unwrap();
    let delivery = page
        .comments
        .iter()
        .find(|comment| comment.id == comment_id)
        .unwrap()
        .provider_delivery
        .as_ref()
        .unwrap();
    assert_eq!(delivery.state, "WAITING");
    assert_eq!(delivery.attempts, 1);
    assert!(delivery.can_retry);

    store
        .retry_provider_delivery(f.owner, f.proposal, comment_id)
        .await
        .unwrap();
    let queued = store
        .comments(f.owner, f.proposal, thread.thread_id, None, None)
        .await
        .unwrap();
    let queued_delivery = queued.comments[0].provider_delivery.as_ref().unwrap();
    assert!(queued_delivery.last_error.is_none());
    assert!(!queued_delivery.can_retry);
    assert_eq!(
        store
            .retry_provider_delivery(f.owner, f.proposal, comment_id)
            .await,
        Err(specspace_infrastructure::discussions::DiscussionStoreError::NotReady)
    );
    assert_eq!(
        sync.run_once().await.unwrap(),
        DiscussionProviderSyncWork::Delivered(event)
    );
    assert_eq!(provider.comments.lock().unwrap().len(), 1);
    assert_eq!(
        store
            .retry_provider_delivery(f.owner, f.proposal, comment_id)
            .await,
        Err(specspace_infrastructure::discussions::DiscussionStoreError::NotReady)
    );
    let retry_audits: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='DISCUSSION_PROVIDER_RETRY_REQUESTED' AND entity_id=$1").bind(thread.thread_id).fetch_one(&pool).await.unwrap();
    assert_eq!(retry_audits, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_conversation_import_is_deduplicated_and_excludes_site_outbox_echoes(
    pool: PgPool,
) {
    let (f, source, _, _) = publication(&pool).await;
    let journal = Arc::new(PgPrSync::new(pool.clone()));
    let dispatcher =
        specspace_infrastructure::pr_sync::PrSyncDispatcher::new(journal.clone(), site());
    let specspace_infrastructure::pr_sync::PrDispatchWork::Enqueued(_, job) =
        dispatcher.run_once().await.unwrap()
    else {
        panic!("expected publication dispatch");
    };
    let prs = Arc::new(Provider::new(pool.clone()));
    let factory = Arc::new(WorkerFactory {
        source,
        prs: prs.clone(),
        repository: f.repository,
    });
    let worker =
        PrSyncWorker::new(journal, factory.clone(), factory, Duration::from_secs(30)).unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(job, PrSyncResolution::Synced)
    );

    let now = chrono::Utc::now();
    let provider = Arc::new(ConversationProvider {
        comments: Mutex::new(vec![
            PullRequestComment {
                id: 601,
                node_id: "ISSUE_COMMENT_601".into(),
                author: "reviewer-example".into(),
                body: "Provider reply, informational only".into(),
                created_at: now,
                updated_at: now,
            },
            PullRequestComment {
                id: 602,
                node_id: "ISSUE_COMMENT_602".into(),
                author: "specspace[bot]".into(),
                body: "Site authored reply\n\n<!-- specspace-outbox:00000000-0000-0000-0000-000000000001 -->".into(),
                created_at: now,
                updated_at: now,
            },
        ]),
        fail_writes: AtomicUsize::new(0),
    });
    let conversation_factory = Arc::new(ConversationFactory {
        repository: f.repository,
        provider,
    });
    let importer = ProviderConversationSync::new(pool.clone(), conversation_factory);
    assert_eq!(
        importer.run_once().await.unwrap(),
        ProviderConversationSyncWork::Synced(f.proposal, 1)
    );
    let visible = PgDiscussions::new(pool.clone())
        .provider_conversation_comments(f.owner, f.proposal)
        .await
        .unwrap();
    let sync_status = PgDiscussions::new(pool.clone())
        .provider_conversation_sync_status(f.owner, f.proposal)
        .await
        .unwrap();
    assert_eq!(sync_status.state, "WAITING");
    assert_eq!(sync_status.attempts, 1);
    assert!(sync_status.synced_at.is_some());
    assert_eq!(sync_status.last_error, None);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].provider_comment_id, 601);
    assert_eq!(visible[0].author, "reviewer-example");
    assert_eq!(visible[0].source, "github");
    let internal_revisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM discussion_revisions WHERE proposal_id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    let official_reviews: i64 =
        sqlx::query_scalar("SELECT count(*) FROM official_reviews WHERE proposal_id=$1")
            .bind(f.proposal)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((internal_revisions, official_reviews), (0, 0));

    sqlx::query("UPDATE provider_conversation_sync SET next_at=clock_timestamp()-interval '1 second' WHERE proposal_id=$1")
        .bind(f.proposal).execute(&pool).await.unwrap();
    assert_eq!(
        importer.run_once().await.unwrap(),
        ProviderConversationSyncWork::Synced(f.proposal, 1)
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM provider_conversation_comments WHERE proposal_id=$1",
    )
    .bind(f.proposal)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
}
struct Provider {
    pool: PgPool,
    pr: Mutex<Option<PullRequest>>,
    lists: AtomicUsize,
    gets: AtomicUsize,
    creates: AtomicUsize,
    updates: AtomicUsize,
    list_mode: AtomicUsize,
    get_mode: AtomicUsize,
    write_mode: AtomicUsize,
    hook: Mutex<Option<(&'static str, &'static str, Uuid)>>,
    lease_to_check: Mutex<Option<Uuid>>,
    gate: AtomicUsize,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl Provider {
    fn new(pool: PgPool) -> Self {
        Self {
            pool,
            pr: Mutex::new(None),
            lists: AtomicUsize::new(0),
            gets: AtomicUsize::new(0),
            creates: AtomicUsize::new(0),
            updates: AtomicUsize::new(0),
            list_mode: AtomicUsize::new(0),
            get_mode: AtomicUsize::new(0),
            write_mode: AtomicUsize::new(0),
            hook: Mutex::new(None),
            lease_to_check: Mutex::new(None),
            gate: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
    async fn hook(&self, stage: &str) {
        let hook = {
            let mut h = self.hook.lock().unwrap();
            if h.as_ref().is_some_and(|h| h.0 == stage) {
                h.take()
            } else {
                None
            }
        };
        if let Some((_, sql, id)) = hook {
            sqlx::query(sql).bind(id).execute(&self.pool).await.unwrap();
        }
    }
    async fn gate(&self, stage: usize) {
        if self.gate.load(Ordering::SeqCst) == stage {
            self.started.notify_one();
            self.release.notified().await;
        }
    }
    fn writes(&self) -> usize {
        self.creates.load(Ordering::SeqCst) + self.updates.load(Ordering::SeqCst)
    }
}
#[async_trait]
impl PullRequestProvider for Provider {
    async fn pull_requests(
        &self,
        scope: &PullRequestScope,
        page: PullRequestPage,
    ) -> Result<PullRequestListing, PullRequestError> {
        assert_eq!(scope.repository_id(), 42);
        assert_eq!((page.page(), page.limit()), (1, 2));
        self.lists.fetch_add(1, Ordering::SeqCst);
        let job = *self.lease_to_check.lock().unwrap();
        if let Some(job) = job {
            let renewed: bool = sqlx::query_scalar(
                "SELECT leased_until>clock_timestamp()+interval '30 seconds' FROM jobs WHERE id=$1",
            )
            .bind(job)
            .fetch_one(&self.pool)
            .await
            .unwrap();
            assert!(
                renewed,
                "the preceding provider return must renew the shared lease window"
            );
        }
        self.gate(1).await;
        let mode = self.list_mode.load(Ordering::SeqCst);
        let mut items = if mode == 1 {
            vec![]
        } else {
            self.pr
                .lock()
                .unwrap()
                .as_ref()
                .map(copy)
                .into_iter()
                .collect::<Vec<_>>()
        };
        if mode == 2
            && let Some(pr) = items.first()
        {
            let mut other = copy(pr);
            other.id += 1;
            other.number = PullRequestNumber::new(10).unwrap();
            items.push(other);
        }
        self.hook("list").await;
        Ok(PullRequestListing {
            items,
            next: if mode == 3 {
                Some(PullRequestPage::new(2, 2).unwrap())
            } else {
                None
            },
        })
    }
    async fn pull_request(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
    ) -> Result<PullRequest, PullRequestError> {
        assert_eq!(scope.repository_id(), 42);
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.gate(3).await;
        if self.get_mode.load(Ordering::SeqCst) == 1 {
            return Err(PullRequestError::NotFound);
        }
        let result = self
            .pr
            .lock()
            .unwrap()
            .as_ref()
            .filter(|p| p.number == number)
            .map(copy)
            .ok_or(PullRequestError::NotFound);
        self.hook("get").await;
        result
    }
    async fn create_pull_request(
        &self,
        scope: &PullRequestScope,
        content: &PullRequestContent,
    ) -> Result<PullRequest, PullRequestError> {
        self.creates.fetch_add(1, Ordering::SeqCst);
        if self.write_mode.load(Ordering::SeqCst) == 3 {
            return Err(PullRequestError::Provider(GitError::ProviderRejected));
        }
        let pr = PullRequest {
            id: 77,
            node_id: "PR_SYNTHETIC_9".into(),
            number: PullRequestNumber::new(9).unwrap(),
            repository_id: scope.repository_id(),
            branch: scope.branch().clone(),
            head: sha(1),
            target: sha(2),
            state: PullRequestState::Open,
            draft: true,
            mergeable: None,
            title: content.title().into(),
            body: content.body().into(),
            url: "https://github.com/synthetic/specs/pull/9".into(),
        };
        if self.write_mode.load(Ordering::SeqCst) != 2 {
            *self.pr.lock().unwrap() = Some(copy(&pr));
        }
        self.hook("create").await;
        self.gate(2).await;
        match self.write_mode.load(Ordering::SeqCst) {
            1 | 2 => Err(PullRequestError::Provider(GitError::ResultUnknown)),
            4 => {
                let mut bad = pr;
                bad.body.push_str("invalid reply");
                Ok(bad)
            }
            _ => Ok(pr),
        }
    }
    async fn update_pull_request(
        &self,
        _: &PullRequestScope,
        number: PullRequestNumber,
        content: &PullRequestContent,
    ) -> Result<PullRequest, PullRequestError> {
        self.updates.fetch_add(1, Ordering::SeqCst);
        let pr = {
            let mut stored = self.pr.lock().unwrap();
            let p = stored.as_mut().ok_or(PullRequestError::NotFound)?;
            assert_eq!(number, p.number);
            p.title = content.title().into();
            p.body = content.body().into();
            copy(p)
        };
        self.hook("update").await;
        if self.write_mode.load(Ordering::SeqCst) == 1 {
            Err(PullRequestError::Provider(GitError::ResultUnknown))
        } else {
            Ok(pr)
        }
    }
}
struct WorkerFactory {
    source: Arc<Source>,
    prs: Arc<Provider>,
    repository: Uuid,
}
#[async_trait]
impl BoundProviderFactory for WorkerFactory {
    async fn provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn GitProvider>, ComparisonReadError> {
        assert_eq!(binding.repository, self.repository);
        assert_eq!((binding.remote_id, binding.installation_id), (42, 7));
        Ok(self.source.clone())
    }
}
#[async_trait]
impl PrProviderFactory for WorkerFactory {
    async fn pr_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn PullRequestProvider>, PrProviderError> {
        assert_eq!(binding.repository, self.repository);
        assert_eq!((binding.remote_id, binding.installation_id), (42, 7));
        self.prs.hook("connect").await;
        Ok(self.prs.clone())
    }
}
struct Harness {
    f: Fixture,
    source: Arc<Source>,
    prs: Arc<Provider>,
    factory: Arc<WorkerFactory>,
    job: Uuid,
    intent: PrSyncIntent,
}
impl Harness {
    fn worker(&self, pool: &PgPool) -> Arc<PrSyncWorker> {
        Arc::new(
            PrSyncWorker::new(
                Arc::new(PgPrSync::new(pool.clone())),
                self.factory.clone(),
                self.factory.clone(),
                Duration::from_secs(30),
            )
            .unwrap(),
        )
    }
}
async fn harness(pool: &PgPool) -> Harness {
    let (f, source, _, event) = publication(pool).await;
    let receipt = PgPrSync::new(pool.clone())
        .reserve(f.owner, f.proposal, event, &site())
        .await
        .unwrap();
    let intent = receipt.intent().clone();
    let prs = Arc::new(Provider::new(pool.clone()));
    let factory = Arc::new(WorkerFactory {
        source: source.clone(),
        prs: prs.clone(),
        repository: f.repository,
    });
    Harness {
        f,
        source,
        prs,
        factory,
        job: receipt.job_id,
        intent,
    }
}
async fn due(pool: &PgPool, job: Uuid) {
    sqlx::query("UPDATE jobs SET available_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(job)
        .execute(pool)
        .await
        .unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn operator_recovers_unknown_write_after_editor_revocation_using_only_provider_reads(
    pool: PgPool,
) {
    let h = harness(&pool).await;
    h.prs.write_mode.store(1, Ordering::SeqCst);
    let worker = h.worker(&pool);
    worker.run_once().await.unwrap();
    assert_eq!(h.prs.creates.load(Ordering::SeqCst), 1);
    assert_eq!(state(&pool, h.job).await.0, "UNKNOWN");
    sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
        .bind(h.f.owner)
        .execute(&pool)
        .await
        .unwrap();
    due(&pool, h.job).await;
    worker.run_once().await.unwrap();
    assert_eq!(
        state(&pool, h.job).await,
        ("UNKNOWN".into(), "FAILED".into())
    );
    let admin = user(&pool, h.f.org, "ADMIN", vec![]).await;
    PgPrSync::new(pool.clone())
        .recover(
            admin,
            h.f.proposal,
            h.intent.source().snapshot,
            &specspace_application::pr_recovery::PrRecoveryRequest {
                request_id: Uuid::new_v4(),
                expected_fingerprint: h.intent.source().fingerprint.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Superseded)
    );
    assert_eq!(h.prs.creates.load(Ordering::SeqCst), 1);
    assert_eq!(h.prs.updates.load(Ordering::SeqCst), 0);
    assert_eq!(receipts(&pool).await, (1, 1, 1));
}
async fn state(pool: &PgPool, job: Uuid) -> (String, String) {
    sqlx::query_as("SELECT o.state,j.state FROM jobs j JOIN git_operations o ON o.id=j.operation_id WHERE j.id=$1").bind(job).fetch_one(pool).await.unwrap()
}
async fn receipts(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM pr_sync_writes),(SELECT count(*) FROM proposal_pull_requests),(SELECT count(*) FROM pr_sync_results)").fetch_one(pool).await.unwrap()
}
async fn next_job(pool: &PgPool, h: &Harness) -> Uuid {
    let reader = Arc::new(
        ComparisonReader::new(
            Arc::new(PgComparisonAuthorization::new(pool.clone())),
            h.factory.clone(),
            Duration::from_secs(30),
        )
        .unwrap(),
    );
    let preparer = ReviewPreparer::new(
        Arc::new(PgReviewAuthorization::new(pool.clone())),
        reader,
        h.factory.clone(),
        Duration::from_secs(30),
    )
    .unwrap();
    let (lease, verified) = prepared(pool, &h.f, &preparer, 3).await;
    PgReviewSnapshots::new(pool.clone())
        .publish(&lease, &verified, &preparer)
        .await
        .unwrap();
    let event:Uuid=sqlx::query_scalar("SELECT id FROM outbox WHERE event_type='REVIEW_SNAPSHOT_PUBLISHED' AND entity_id=$1 AND payload->>'operation_id'=$2").bind(h.f.proposal).bind(lease.operation_id().to_string()).fetch_one(pool).await.unwrap();
    PgPrSync::new(pool.clone())
        .reserve(h.f.owner, h.f.proposal, event, &site())
        .await
        .unwrap()
        .job_id
}

#[sqlx::test(migrations = "../../migrations")]
async fn new_projection_updates_the_bound_pr_and_lost_update_replies_only_trigger_reads(
    pool: PgPool,
) {
    for lose_reply in [false, true] {
        let h = harness(&pool).await;
        h.worker(&pool).run_once().await.unwrap();
        let second = next_job(&pool, &h).await;
        if lose_reply {
            h.prs.write_mode.store(1, Ordering::SeqCst);
        }
        let result = h.worker(&pool).run_once().await.unwrap();
        if lose_reply {
            assert_eq!(result, PrSyncWork::Deferred(second));
            due(&pool, second).await;
            assert_eq!(
                h.worker(&pool).run_once().await.unwrap(),
                PrSyncWork::Completed(second, PrSyncResolution::Synced)
            );
        } else {
            assert_eq!(
                result,
                PrSyncWork::Completed(second, PrSyncResolution::Synced)
            );
        }
        assert_eq!(
            (
                h.prs.creates.load(Ordering::SeqCst),
                h.prs.updates.load(Ordering::SeqCst)
            ),
            (1, 1)
        );
        let identity: (i64, String) = sqlx::query_as(
            "SELECT pr_number,provider_id FROM proposal_pull_requests WHERE proposal_id=$1",
        )
        .bind(h.f.proposal)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(identity, (9, "77".into()));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn missing_bound_pr_never_authorizes_replacement_creation(pool: PgPool) {
    let h = harness(&pool).await;
    h.worker(&pool).run_once().await.unwrap();
    let second = next_job(&pool, &h).await;
    *h.prs.pr.lock().unwrap() = None;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(second)
    );
    assert_eq!(
        (
            h.prs.creates.load(Ordering::SeqCst),
            h.prs.updates.load(Ordering::SeqCst)
        ),
        (1, 0)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn successive_short_provider_calls_renew_the_lease_between_boundaries(pool: PgPool) {
    let h = harness(&pool).await;
    *h.prs.hook.lock().unwrap() = Some((
        "connect",
        "UPDATE jobs SET leased_until=clock_timestamp()+interval '5 seconds' WHERE id=$1",
        h.job,
    ));
    *h.prs.lease_to_check.lock().unwrap() = Some(h.job);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn worker_creates_one_draft_verifies_refs_and_publishes_an_exact_receipt(pool: PgPool) {
    let h = harness(&pool).await;
    let worker = h.worker(&pool);
    assert_eq!(
        worker.run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
    assert_eq!(
        (
            h.prs.creates.load(Ordering::SeqCst),
            h.prs.updates.load(Ordering::SeqCst)
        ),
        (1, 0)
    );
    assert_eq!(receipts(&pool).await, (1, 1, 1));
    assert_eq!(
        state(&pool, h.job).await,
        ("SUCCEEDED".into(), "SUCCEEDED".into())
    );
    assert_eq!(worker.run_once().await.unwrap(), PrSyncWork::Idle);
    assert_eq!(h.prs.lists.load(Ordering::SeqCst), 2);
    assert_eq!(h.prs.gets.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn lost_create_reply_reconciles_by_reads_without_a_second_write(pool: PgPool) {
    let h = harness(&pool).await;
    h.prs.write_mode.store(1, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    assert_eq!(
        state(&pool, h.job).await,
        ("UNKNOWN".into(), "QUEUED".into())
    );
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(receipts(&pool).await, (1, 1, 1));
}

#[sqlx::test(migrations = "../../migrations")]
async fn unknown_create_and_eventually_empty_discovery_never_authorize_another_create(
    pool: PgPool,
) {
    let h = harness(&pool).await;
    h.prs.write_mode.store(2, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(receipts(&pool).await, (1, 0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn positive_write_receipt_can_be_verified_even_while_the_list_is_eventually_empty(
    pool: PgPool,
) {
    let h = harness(&pool).await;
    h.prs.list_mode.store(1, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(h.prs.gets.load(Ordering::SeqCst), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn list_presence_followed_by_get_404_is_not_proof_of_absence(pool: PgPool) {
    let h = harness(&pool).await;
    *h.prs.pr.lock().unwrap() = Some(record(&h.intent));
    h.prs.get_mode.store(1, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    assert_eq!(h.prs.writes(), 0);
    assert_eq!(receipts(&pool).await, (0, 0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn conflicting_foreign_or_incomplete_discovery_stops_without_writing(pool: PgPool) {
    for mode in 0..4 {
        let h = harness(&pool).await;
        let mut pr = record(&h.intent);
        match mode {
            0 => h.prs.list_mode.store(2, Ordering::SeqCst),
            1 => h.prs.list_mode.store(3, Ordering::SeqCst),
            2 => pr.body = "Unmanaged human PR".into(),
            _ => pr.branch = BranchName::parse("change/foreign").unwrap(),
        }
        *h.prs.pr.lock().unwrap() = Some(pr);
        assert_eq!(
            h.worker(&pool).run_once().await.unwrap(),
            PrSyncWork::Stopped(h.job)
        );
        assert_eq!(h.prs.writes(), 0);
        assert_eq!(receipts(&pool).await, (0, 0, 0));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn current_provider_head_and_main_are_checked_before_the_write_boundary(pool: PgPool) {
    for head_changed in [false, true] {
        let h = harness(&pool).await;
        if head_changed {
            h.source.branch_head.store(9, Ordering::SeqCst);
        } else {
            h.source.target.store(9, Ordering::SeqCst);
        }
        assert_eq!(
            h.worker(&pool).run_once().await.unwrap(),
            PrSyncWork::Stopped(h.job)
        );
        assert_eq!(h.prs.writes(), 0);
        assert_eq!(receipts(&pool).await, (0, 0, 0));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn connecting_or_discovering_with_revoked_scope_never_reaches_a_write(pool: PgPool) {
    for stage in ["connect", "list"] {
        let h = harness(&pool).await;
        *h.prs.hook.lock().unwrap() = Some((
            stage,
            "UPDATE users SET status='DISABLED' WHERE id=$1",
            h.f.owner,
        ));
        assert_eq!(
            h.worker(&pool).run_once().await.unwrap(),
            PrSyncWork::Stopped(h.job)
        );
        assert_eq!(h.prs.writes(), 0);
        assert_eq!(receipts(&pool).await, (0, 0, 0));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn revocation_after_a_write_retains_uncertainty_and_never_publishes_a_binding(pool: PgPool) {
    let h = harness(&pool).await;
    *h.prs.hook.lock().unwrap() = Some((
        "create",
        "UPDATE users SET status='DISABLED' WHERE id=$1",
        h.f.owner,
    ));
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Stopped(h.job)
    );
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(
        state(&pool, h.job).await,
        ("UNKNOWN".into(), "FAILED".into())
    );
    assert_eq!(receipts(&pool).await, (1, 0, 0));
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_local_change_after_write_resolves_the_old_projection_as_superseded(pool: PgPool) {
    let h = harness(&pool).await;
    *h.prs.hook.lock().unwrap() = Some((
        "create",
        "UPDATE proposals SET description='Changed after provider write',version=version+1 WHERE id=$1",
        h.f.proposal,
    ));
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Superseded)
    );
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(
        state(&pool, h.job).await,
        ("SUCCEEDED".into(), "CANCELLED".into())
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_ref_disagreement_after_write_is_observed_again_before_any_success(pool: PgPool) {
    let h = harness(&pool).await;
    h.prs.write_mode.store(1, Ordering::SeqCst);
    h.worker(&pool).run_once().await.unwrap();
    h.source.target.store(9, Ordering::SeqCst);
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    assert_eq!(receipts(&pool).await, (1, 0, 0));
    h.prs.pr.lock().unwrap().as_mut().unwrap().target = sha(9);
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Superseded)
    );
    assert_eq!(h.prs.writes(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn provider_backoff_is_preserved_and_no_write_occurs_during_the_delay(pool: PgPool) {
    let h = harness(&pool).await;
    *h.source.failure.lock().unwrap() = Some(GitError::RateLimited {
        retry_after_seconds: Some(37),
    });
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    let delayed: bool = sqlx::query_scalar(
        "SELECT available_at>clock_timestamp()+interval '30 seconds' FROM jobs WHERE id=$1",
    )
    .bind(h.job)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(delayed);
    assert_eq!(h.worker(&pool).run_once().await.unwrap(), PrSyncWork::Idle);
    assert_eq!(h.prs.writes(), 0);
    *h.source.failure.lock().unwrap() = None;
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn malformed_write_reply_reconciles_the_real_exact_metadata_without_repeating_the_write(
    pool: PgPool,
) {
    let h = harness(&pool).await;
    h.prs.write_mode.store(4, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Deferred(h.job)
    );
    due(&pool, h.job).await;
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
    assert_eq!(h.prs.writes(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn shutdown_during_creation_recovers_through_read_only_observation(pool: PgPool) {
    let h = harness(&pool).await;
    h.prs.gate.store(2, Ordering::SeqCst);
    let worker = h.worker(&pool);
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move { worker.run(stopped).await });
    tokio::time::timeout(Duration::from_secs(10), h.prs.started.notified())
        .await
        .unwrap();
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h.prs.writes(), 1);
    assert_eq!(
        state(&pool, h.job).await,
        ("RUNNING".into(), "RUNNING".into())
    );
    sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(h.job)
        .execute(&pool)
        .await
        .unwrap();
    h.prs.gate.store(0, Ordering::SeqCst);
    assert_eq!(
        h.worker(&pool).run_once().await.unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
    assert_eq!(h.prs.writes(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn long_provider_reads_renew_the_lease_without_restarting_or_writing_early(pool: PgPool) {
    let h = harness(&pool).await;
    // Snapshot preparation may have left one notification permit behind.
    let _ = tokio::time::timeout(Duration::from_millis(5), h.source.started.notified()).await;
    h.source.blocked.store(true, Ordering::SeqCst);
    let worker = h.worker(&pool);
    let task = tokio::spawn(async move { worker.run_once().await });
    tokio::time::timeout(Duration::from_secs(5), h.source.started.notified())
        .await
        .unwrap();
    let before: sqlx::types::chrono::DateTime<sqlx::types::chrono::Utc> =
        sqlx::query_scalar("SELECT heartbeat_at FROM jobs WHERE id=$1")
            .bind(h.job)
            .fetch_one(&pool)
            .await
            .unwrap();
    tokio::time::sleep(Duration::from_secs(16)).await;
    let renewed: bool = sqlx::query_scalar("SELECT heartbeat_at>$2 FROM jobs WHERE id=$1")
        .bind(h.job)
        .bind(before)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(renewed);
    assert_eq!(h.prs.writes(), 0);
    h.source.blocked.store(false, Ordering::SeqCst);
    h.source.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap(),
        PrSyncWork::Completed(h.job, PrSyncResolution::Synced)
    );
}
