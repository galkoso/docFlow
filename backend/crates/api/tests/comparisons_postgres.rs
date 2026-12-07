use async_trait::async_trait;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use specspace_api::{AppState, auth::CookiePolicy, router};
use specspace_application::comparison_file::{
    ComparisonFileAuthorization, ComparisonFileReader, FileReadContext, FileReadError,
};
use specspace_application::comparison_reader::{
    BoundProviderFactory, ComparisonReadError, RepositoryBinding,
};
use specspace_domain::{BranchName, RepositoryPath};
use specspace_git_adapter::{
    CommitMetadata, CommitReceipt, CommitRequest, CommitSha, FileEntry, FileMode, GitError,
    GitProvider, blob,
};
use specspace_infrastructure::{
    comparison_worker::{ComparisonWork, ComparisonWorker},
    sessions::SessionStore,
};
use sqlx::PgPool;
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;
const OLD: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";
const MAIN: &str = "3333333333333333333333333333333333333333";
#[path = "comparisons_postgres/reviews.rs"]
mod reviews;
fn sha(value: &str) -> CommitSha {
    CommitSha::parse(value).unwrap()
}
struct Provider {
    files: BTreeMap<String, String>,
    images: BTreeMap<String, Vec<u8>>,
    reads: AtomicUsize,
    ref_reads: AtomicUsize,
    backoff: AtomicUsize,
    reused_media: AtomicBool,
    before_media: AtomicBool,
    base_updated: AtomicBool,
    hook: Mutex<Option<(PgPool, Uuid)>>,
}
impl Provider {
    fn text(&self, commit: &CommitSha, path: &str) -> String {
        let mut text = self.files[path].clone();
        if self.reused_media.load(Ordering::SeqCst)
            && commit.as_str() == HEAD
            && path == "docs/0.md"
        {
            text.push_str(&format!(
                "\n![Reused image]({})\n",
                self.images.keys().next().unwrap()
            ));
        }
        if self.before_media.load(Ordering::SeqCst) && commit.as_str() == OLD && path == "docs/0.md"
        {
            text.push_str(&format!(
                "\n![Before image]({})\n",
                self.images.keys().next().unwrap()
            ));
        }
        if commit.as_str() == HEAD && (path.ends_with(".md") || path == "assets/change.png") {
            text.replace("before", "edited")
        } else {
            text
        }
    }
}
#[async_trait]
impl GitProvider for Provider {
    async fn main_head(&self) -> Result<CommitSha, GitError> {
        self.ref_reads.fetch_add(1, Ordering::SeqCst);
        if self
            .backoff
            .compare_exchange(1, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return Err(GitError::RateLimited {
                retry_after_seconds: Some(13),
            });
        }
        Ok(sha(MAIN))
    }
    async fn branch_head(&self, _: &BranchName) -> Result<CommitSha, GitError> {
        self.ref_reads.fetch_add(1, Ordering::SeqCst);
        Ok(sha(HEAD))
    }
    async fn create_branch(&self, _: &BranchName, _: &CommitSha) -> Result<CommitSha, GitError> {
        panic!("comparison cannot mutate Git")
    }
    async fn commit(&self, _: CommitRequest<'_>) -> Result<CommitSha, GitError> {
        panic!("comparison cannot mutate Git")
    }
    async fn read_text(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
    ) -> Result<String, GitError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match self.backoff.load(Ordering::SeqCst) {
            2 => {
                return Err(GitError::RateLimited {
                    retry_after_seconds: Some(13),
                });
            }
            3 => return Ok("forged source".into()),
            4 => return Err(GitError::FileMissing),
            _ => {}
        }
        let hook = self.hook.lock().unwrap().take();
        if let Some((pool, actor)) = hook {
            sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
                .bind(actor)
                .execute(&pool)
                .await
                .unwrap();
        }
        Ok(self.text(commit, path.as_str()))
    }
    async fn read_bytes(
        &self,
        commit: &CommitSha,
        path: &RepositoryPath,
        limit: usize,
    ) -> Result<Vec<u8>, GitError> {
        assert!(
            commit.as_str() == HEAD
                || self.before_media.load(Ordering::SeqCst) && commit.as_str() == OLD
        );
        assert_eq!(limit, specspace_document_engine::media::MAX_ASSET_BYTES);
        self.reads.fetch_add(1, Ordering::SeqCst);
        match self.backoff.load(Ordering::SeqCst) {
            2 => {
                return Err(GitError::RateLimited {
                    retry_after_seconds: Some(13),
                });
            }
            3 => return Ok(b"forged source".to_vec()),
            4 => return Err(GitError::FileMissing),
            _ => {}
        }
        let hook = self.hook.lock().unwrap().take();
        if let Some((pool, actor)) = hook {
            sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
                .bind(actor)
                .execute(&pool)
                .await
                .unwrap();
        }
        Ok(self.images[path.as_str()].clone())
    }
    async fn list_files(&self, commit: &CommitSha) -> Result<Vec<FileEntry>, GitError> {
        Ok(self
            .files
            .keys()
            .filter(|path| {
                !(path.as_str() == "docs/added.md" && commit.as_str() != HEAD
                    || path.as_str() == "docs/deleted.md" && commit.as_str() == HEAD)
            })
            .map(|path| {
                let text = self.text(commit, path);
                FileEntry {
                    path: RepositoryPath::parse(path).unwrap(),
                    blob_sha: blob::oid(text.as_bytes(), 40).unwrap(),
                    size: text.len() as u64,
                    mode: FileMode::Regular,
                }
            })
            .chain(
                self.images
                    .iter()
                    .filter(|_| commit.as_str() == HEAD || self.reused_media.load(Ordering::SeqCst))
                    .map(|(path, bytes)| FileEntry {
                        path: RepositoryPath::parse(path).unwrap(),
                        blob_sha: blob::oid(bytes, 40).unwrap(),
                        size: bytes.len() as u64,
                        mode: FileMode::Regular,
                    }),
            )
            .collect())
    }
    async fn commit_metadata(&self, _: &CommitSha) -> Result<CommitMetadata, GitError> {
        panic!("unused metadata")
    }
    async fn commit_receipt(&self, _: &CommitSha) -> Result<CommitReceipt, GitError> {
        panic!("no mutation evidence required")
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
        Ok(sha(if self.base_updated.load(Ordering::SeqCst) {
            MAIN
        } else {
            OLD
        }))
    }
    async fn is_ancestor(&self, a: &CommitSha, b: &CommitSha) -> Result<bool, GitError> {
        Ok(a == b
            || a.as_str() == OLD && [HEAD, MAIN].contains(&b.as_str())
            || self.base_updated.load(Ordering::SeqCst) && a.as_str() == MAIN && b.as_str() == HEAD)
    }
}
struct Factory {
    provider: Arc<Provider>,
    repository: Uuid,
}
#[async_trait]
impl BoundProviderFactory for Factory {
    async fn provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn GitProvider>, ComparisonReadError> {
        assert_eq!(binding.repository, self.repository);
        assert_eq!(binding.remote_id, 42);
        assert_eq!(binding.installation_id, 7);
        Ok(self.provider.clone())
    }
}

struct User {
    id: Uuid,
    token: String,
    csrf: String,
}
struct Fixture {
    actor: User,
    owner: User,
    proposal: Uuid,
    organization: Uuid,
    app: Router,
    worker: ComparisonWorker,
    review_worker: specspace_infrastructure::review_worker::ReviewWorker,
    provider: Arc<Provider>,
    slots: Arc<tokio::sync::Semaphore>,
    file_resolves: Arc<AtomicUsize>,
}
struct RevokingFileAuthorization {
    store: Arc<dyn ComparisonFileAuthorization>,
    pool: PgPool,
    actor: Uuid,
    calls: Arc<AtomicUsize>,
    fail_at: usize,
}
#[async_trait]
impl ComparisonFileAuthorization for RevokingFileAuthorization {
    async fn resolve_file(
        &self,
        actor: Uuid,
        proposal: Uuid,
        snapshot: Uuid,
        file: &str,
    ) -> Result<FileReadContext, FileReadError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) + 1 == self.fail_at {
            sqlx::query("UPDATE users SET status='DISABLED' WHERE id=$1")
                .bind(self.actor)
                .execute(&self.pool)
                .await
                .unwrap();
        }
        self.store
            .resolve_file(actor, proposal, snapshot, file)
            .await
    }
}
async fn user(pool: &PgPool, organization: Uuid, role: &str) -> User {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,issuer,external_subject,display_name) VALUES($1,'fixture',$1::text,'Synthetic diff HTTP user')").bind(id).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,$3)")
        .bind(organization)
        .bind(id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    let credentials = SessionStore::new(pool.clone())
        .mint(id, 3600)
        .await
        .unwrap();
    User {
        id,
        token: credentials.session_cookie_value().to_owned(),
        csrf: credentials.csrf_cookie_value().to_owned(),
    }
}
async fn fixture(pool: &PgPool, configured: bool) -> Fixture {
    fixture_source(pool, configured, "PRIVATE SOURCE SENTINEL before", false).await
}
async fn fixture_source(pool: &PgPool, configured: bool, body: &str, asset: bool) -> Fixture {
    fixture_options(pool, configured, body, asset, None, false).await
}
async fn fixture_options(
    pool: &PgPool,
    configured: bool,
    body: &str,
    asset: bool,
    revoke_at: Option<usize>,
    presence: bool,
) -> Fixture {
    fixture_review_options(pool, configured, body, asset, revoke_at, presence, false).await
}
async fn fixture_review_options(
    pool: &PgPool,
    configured: bool,
    body: &str,
    asset: bool,
    revoke_at: Option<usize>,
    presence: bool,
    review_media: bool,
) -> Fixture {
    let organization = Uuid::new_v4();
    let repository = Uuid::new_v4();
    let proposal = Uuid::new_v4();
    let team = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Synthetic HTTP diff organization')")
        .bind(organization)
        .execute(pool)
        .await
        .unwrap();
    let actor = user(pool, organization, "READER").await;
    let owner = user(pool, organization, "ADMIN").await;
    sqlx::query("INSERT INTO teams(id,organization_id,name) VALUES($1,$2,'Synthetic team')")
        .bind(team)
        .bind(organization)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repositories(id,organization_id,provider,remote_id,installation_id) VALUES($1,$2,'GITHUB','42','7')").bind(repository).bind(organization).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO proposals(id,organization_id,repository_id,title,description,branch,owner_id,author_id,team_id,state,ui_impact,base_sha,head_sha,target_sha) VALUES($1,$2,$3,'Synthetic HTTP comparison','Synthetic comparison description','change/compare',$4,$4,$5,'DRAFT','UNDECIDED',$6,$7,$6)")
        .bind(proposal).bind(organization).bind(repository).bind(owner.id).bind(team).bind(OLD).bind(HEAD).execute(pool).await.unwrap();
    let mut files = BTreeMap::new();
    let entries:Vec<_>=(0..3).map(|n| {
        let path=format!("docs/{n}.md");let id=format!("DOC-{n}");files.insert(path.clone(),format!("---\ndocument_id: {id}\ntitle: Synthetic\nowner_team: fixture\nschema_version: 1\n---\n{body}\n"));json!({"document_id":id,"path":path})
    }).collect();
    files.insert(
        ".specspace/catalog.json".into(),
        json!({"schema_version":1,"documents":entries}).to_string(),
    );
    if asset && !review_media {
        files.insert(
            "assets/change.png".into(),
            "opaque fixture bytes before".into(),
        );
    }
    if presence {
        for (path, id) in [
            ("docs/added.md", "DOC-ADDED"),
            ("docs/deleted.md", "DOC-DELETED"),
        ] {
            files.insert(path.into(), format!("---\ndocument_id: {id}\ntitle: Presence\nowner_team: fixture\nschema_version: 1\n---\n{body}\n"));
        }
    }
    let mut images = BTreeMap::new();
    if asset {
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/repository/assets");
        let bytes = std::fs::read(
            std::fs::read_dir(root)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path(),
        )
        .unwrap();
        images.insert(format!("assets/{:x}.png", Sha256::digest(&bytes)), bytes);
    }
    let provider = Arc::new(Provider {
        files,
        images,
        reads: AtomicUsize::new(0),
        ref_reads: AtomicUsize::new(0),
        backoff: AtomicUsize::new(0),
        reused_media: AtomicBool::new(false),
        before_media: AtomicBool::new(false),
        base_updated: AtomicBool::new(false),
        hook: Mutex::new(None),
    });
    let mut state = AppState::new(pool.clone());
    state.cookies = CookiePolicy::new("http://localhost:4200", true).unwrap();
    let file_resolves = Arc::new(AtomicUsize::new(0));
    if configured {
        let source = Arc::new(Factory {
            provider: provider.clone(),
            repository,
        });
        state.configure_comparison_source(source.clone());
        if let Some(fail_at) = revoke_at {
            state.review_files = Arc::new(state.review_files.with_authorization(Arc::new(
                RevokingFileAuthorization {
                    store: Arc::new(
                        specspace_infrastructure::review_files::PgReviewFileAuthorization::new(
                            pool.clone(),
                        ),
                    ),
                    pool: pool.clone(),
                    actor: actor.id,
                    calls: file_resolves.clone(),
                    fail_at,
                },
            )));
            state.comparison_files = Arc::new(
                ComparisonFileReader::new(
                    Arc::new(RevokingFileAuthorization {
                        store: state.comparison_jobs.clone(),
                        pool: pool.clone(),
                        actor: actor.id,
                        calls: file_resolves.clone(),
                        fail_at,
                    }),
                    source,
                    Duration::from_secs(60),
                )
                .unwrap(),
            );
        }
    }
    let slots = state.render_slots.clone();
    let worker = state.comparison_worker(Duration::from_secs(900)).unwrap();
    let review_worker = state.review_worker(Duration::from_secs(30)).unwrap();
    Fixture {
        actor,
        owner,
        proposal,
        organization,
        app: router(state),
        worker,
        review_worker,
        provider,
        slots,
        file_resolves,
    }
}

async fn close_proposal_for_test(pool: &PgPool, f: &Fixture) {
    let version: i64 = sqlx::query_scalar("SELECT version FROM proposals WHERE id=$1")
        .bind(f.proposal)
        .fetch_one(pool)
        .await
        .unwrap();
    let response = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/proposals/{}/close", f.proposal))
                .header("Cookie", format!("specspace-session={}", f.owner.token))
                .header("X-Expected-Actor", f.owner.id.to_string())
                .header("Origin", "http://localhost:4200")
                .header("X-XSRF-TOKEN", &f.owner.csrf)
                .header("Content-Type", "application/json")
                .body(Body::from(
                    json!({"expected_version":version,"reason":"Test fixture closure"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::OK, "{value}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn application_state_binds_review_preparation_to_the_configured_comparison_source(
    pool: PgPool,
) {
    use specspace_application::{
        proposal::{IdempotencyKey, UiImpact},
        review_configuration::{
            ReviewArea, ReviewConfigurationRequest, ReviewSettings, ReviewerSelection,
        },
        review_submission::{ReviewSubmissionRequest, ValidatedReviewSubmission},
    };
    use specspace_infrastructure::{
        review_configuration::PgReviewConfiguration, review_submissions::PgReviewSubmissions,
        review_worker::ReviewWork,
    };
    for configured in [true, false] {
        let f = fixture(&pool, configured).await;
        let product = user(&pool, f.organization, "REVIEWER").await;
        let development = user(&pool, f.organization, "REVIEWER").await;
        for (id, domain) in [(product.id, "PRODUCT"), (development.id, "DEVELOPMENT")] {
            sqlx::query("UPDATE memberships SET review_domains=ARRAY[$3::text] WHERE organization_id=$1 AND user_id=$2").bind(f.organization).bind(id).bind(domain).execute(&pool).await.unwrap();
        }
        PgReviewConfiguration::new(pool.clone())
            .update(
                f.owner.id,
                f.proposal,
                ReviewConfigurationRequest {
                    request_id: Uuid::new_v4(),
                    expected_head_sha: HEAD.into(),
                    expected_proposal_version: 1,
                    expected_configuration_version: 1,
                    settings: ReviewSettings {
                        ui_impact: UiImpact::No,
                        ui_impact_reason: Some("No UI changes".into()),
                        assignments: vec![
                            ReviewerSelection {
                                reviewer_id: product.id,
                                domain: ReviewArea::Product,
                                required: true,
                            },
                            ReviewerSelection {
                                reviewer_id: development.id,
                                domain: ReviewArea::Development,
                                required: true,
                            },
                        ],
                    },
                },
            )
            .await
            .unwrap();
        let submissions = PgReviewSubmissions::new(pool.clone());
        let input = ValidatedReviewSubmission::new(
            f.owner.id,
            f.proposal,
            ReviewSubmissionRequest {
                expected_head_sha: HEAD.into(),
                expected_target_sha: MAIN.into(),
                expected_proposal_version: 2,
                expected_configuration_version: 2,
                expected_policy_version: 1,
            },
        )
        .unwrap();
        let ticket = submissions
            .reserve(
                &input,
                &IdempotencyKey::parse(Uuid::new_v4().to_string()).unwrap(),
            )
            .await
            .unwrap();
        let result = f.review_worker.run_once().await.unwrap();
        let status = submissions.status(f.owner.id, ticket.job_id).await.unwrap();
        if configured {
            assert_eq!(result, ReviewWork::Completed(ticket.job_id));
            assert!(f.provider.reads.load(Ordering::SeqCst) > 0);
            assert!(status.publication.is_some());
            assert_eq!(status.phase, "SNAPSHOT_READY");
        } else {
            assert_eq!(result, ReviewWork::Failed(ticket.job_id));
            assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
            assert_eq!(status.error_code.as_deref(), Some("REVIEW_SETUP_REQUIRED"));
            assert!(status.publication.is_none());
        }
    }
}
async fn get(
    app: &Router,
    user: &User,
    uri: &str,
    bound: bool,
) -> (StatusCode, Value, Option<String>, Option<String>) {
    let mut request = Request::builder()
        .uri(uri)
        .header("Cookie", format!("specspace-session={}", user.token));
    if bound {
        request = request.header("X-Expected-Actor", user.id.to_string());
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let location = response
        .headers()
        .get("Location")
        .map(|v| v.to_str().unwrap().to_owned());
    let retry = response
        .headers()
        .get("Retry-After")
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap(),
        location,
        retry,
    )
}
fn prepare(f: &Fixture, request: Uuid) -> String {
    format!("/api/v1/proposals/{}/diff?request_id={request}", f.proposal)
}
#[sqlx::test(migrations = "../../migrations")]
async fn queued_http_comparison_becomes_a_pinned_paged_result_and_a_typed_generic_job(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let request = prepare(&f, Uuid::new_v4());
    let (status, pending, location, retry) = get(&f.app, &f.actor, &request, true).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{pending}");
    assert_eq!(retry.as_deref(), Some("2"));
    assert_eq!(pending["phase"], "QUEUED");
    assert!(pending["summary"].is_null() && pending["page"].is_null());
    let location = location.unwrap();
    assert!(location.contains("?snapshot="));
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
    let job = format!("/api/v1/jobs/{}", pending["job_id"].as_str().unwrap());
    let (status, job_pending, _, _) = get(&f.app, &f.actor, &job, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(job_pending["kind"], "COMPARE_PROPOSAL");
    assert_eq!(
        job_pending["comparison"]["snapshot_id"],
        pending["snapshot_id"]
    );
    assert!(job_pending["comparison"]["content_id"].is_null());
    assert_eq!(
        f.worker.run_once().await.unwrap(),
        ComparisonWork::Completed(Uuid::parse_str(pending["job_id"].as_str().unwrap()).unwrap())
    );
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, ready, _, retry) = get(
        &f.app,
        &f.actor,
        &format!("{location}&offset=0&limit=1"),
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    assert!(retry.is_none());
    assert_eq!(ready["state"], "READY");
    assert_eq!(ready["summary"]["merge_base_sha"], OLD);
    assert_eq!(ready["page"]["total"], 3);
    assert_eq!(ready["page"]["files"].as_array().unwrap().len(), 1);
    assert_eq!(ready["page"]["next_offset"], 1);
    assert!(ready["completed_at"].as_str().unwrap().ends_with('Z'));
    assert!(!ready.to_string().contains("PRIVATE SOURCE SENTINEL"));
    assert!(!ready.to_string().contains("installation"));
    let (_, rest, _, _) = get(
        &f.app,
        &f.actor,
        &format!("{location}&offset=1&limit=100"),
        true,
    )
    .await;
    assert_eq!(rest["page"]["files"].as_array().unwrap().len(), 2);
    assert_eq!(rest["page"]["content_id"], ready["summary"]["content_id"]);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
    let (_, job_ready, _, _) = get(&f.app, &f.actor, &job, true).await;
    assert_eq!(job_ready["phase"], "READY");
    assert_eq!(
        job_ready["comparison"]["content_id"],
        ready["summary"]["content_id"]
    );
    let (_, replay, _, _) = get(&f.app, &f.actor, &request, true).await;
    assert_eq!(replay["snapshot_id"], pending["snapshot_id"]);
}
#[sqlx::test(migrations = "../../migrations")]
async fn malformed_or_unbound_queries_never_reserve_work_and_shared_cookie_changes_cannot_retarget_it(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let request = prepare(&f, Uuid::new_v4());
    assert_eq!(
        get(&f.app, &f.actor, &request, false).await.0,
        StatusCode::CONFLICT
    );
    for suffix in [
        "",
        "?request_id=bad",
        "?request_id=00000000-0000-0000-0000-000000000000",
        "?snapshot=bad",
        "?snapshot=00000000-0000-0000-0000-000000000001&head=bad",
        "?request_id=00000000-0000-4000-8000-000000000001&offset=0",
        "?request_id=00000000-0000-4000-8000-000000000001&head=bad",
        "?request_id=00000000-0000-4000-8000-000000000001&unknown=1",
        "?snapshot=00000000-0000-4000-8000-000000000001&limit=101",
        "?request_id=00000000-0000-4000-8000-000000000001&request_id=00000000-0000-4000-8000-000000000002",
    ] {
        assert_eq!(
            get(
                &f.app,
                &f.actor,
                &format!("/api/v1/proposals/{}/diff{suffix}", f.proposal),
                true
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "{suffix}"
        );
    }
    for duplicate in [false, true] {
        let mut builder = Request::builder()
            .uri(&request)
            .header("Cookie", format!("specspace-session={}", f.owner.token))
            .header("X-Expected-Actor", f.actor.id.to_string());
        if duplicate {
            builder = builder.header("X-Expected-Actor", f.actor.id.to_string());
        }
        let response = f
            .app
            .clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }
    let response = f
        .app
        .clone()
        .oneshot(Request::builder().uri(request).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM comparison_snapshots")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
}
#[sqlx::test(migrations = "../../migrations")]
async fn every_page_and_job_read_rechecks_private_actor_membership_and_repository_binding(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let (_, ticket, location, _) = get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    f.worker.run_once().await.unwrap();
    let location = location.unwrap();
    let job = format!("/api/v1/jobs/{}", ticket["job_id"].as_str().unwrap());
    assert_eq!(
        get(&f.app, &f.actor, &job, false).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        get(&f.app, &f.owner, &location, true).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&f.app, &f.owner, &job, true).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(f.proposal).execute(&pool).await.unwrap();
    assert_eq!(
        get(&f.app, &f.actor, &location, true).await.0,
        StatusCode::CONFLICT
    );
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)").bind(f.proposal).execute(&pool).await.unwrap();
    // Keep a valid login in another organization while revoking this scope.
    let other_org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name) VALUES($1,'Other organization')")
        .bind(other_org)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO memberships(organization_id,user_id,role) VALUES($1,$2,'READER')")
        .bind(other_org)
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM memberships WHERE organization_id=$1 AND user_id=$2")
        .bind(f.organization)
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(&f.app, &f.actor, &location, true).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&f.app, &f.actor, &job, true).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("DELETE FROM memberships WHERE user_id=$1")
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(&f.app, &f.actor, &location, true).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get(&f.app, &f.actor, &job, true).await.0,
        StatusCode::UNAUTHORIZED
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn historical_results_keep_their_content_and_report_current_closed_context_without_new_git_reads(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let request = prepare(&f, Uuid::new_v4());
    let (_, ticket, location, _) = get(&f.app, &f.actor, &request, true).await;
    f.worker.run_once().await.unwrap();
    let reads = f.provider.reads.load(Ordering::SeqCst);
    sqlx::query("UPDATE proposals SET head_sha=repeat('4',40),version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .execute(&pool)
        .await
        .unwrap();
    close_proposal_for_test(&pool, &f).await;
    let (status, historical, _, _) = get(&f.app, &f.actor, &location.unwrap(), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(historical["snapshot_id"], ticket["snapshot_id"]);
    assert_eq!(historical["summary"]["head_sha"], HEAD);
    assert_eq!(historical["summary"]["proposal_version"], 1);
    assert_eq!(historical["current_proposal_version"], 3);
    assert_eq!(historical["current_proposal_state"], "CLOSED");
    assert_eq!(historical["context_changed"], true);
    assert_eq!(historical["historical_head"], true);
    let (_, replay, _, _) = get(&f.app, &f.actor, &request, true).await;
    assert_eq!(replay["snapshot_id"], ticket["snapshot_id"]);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
}
#[sqlx::test(migrations = "../../migrations")]
async fn changed_replay_and_admission_limits_are_explicit_without_duplicate_jobs(pool: PgPool) {
    let f = fixture(&pool, true).await;
    let request = prepare(&f, Uuid::new_v4());
    get(&f.app, &f.actor, &request, true).await;
    let (status, error, _, _) = get(&f.app, &f.actor, &format!("{request}&head={OLD}"), true).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"]["code"], "IDEMPOTENCY_MISMATCH");
    get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    let (status, error, _, retry) = get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(retry.as_deref(), Some("60"));
    assert_eq!(error["error"]["code"], "COMPARISON_LIMIT");
    assert_eq!(
        get(&f.app, &f.actor, &request, true).await.0,
        StatusCode::ACCEPTED
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn missing_setup_and_worker_failures_are_terminal_statuses_without_fake_ready_pages(
    pool: PgPool,
) {
    let f = fixture(&pool, false).await;
    let (_, _, location, _) = get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    assert!(matches!(
        f.worker.run_once().await.unwrap(),
        ComparisonWork::Failed(_)
    ));
    let (status, failed, _, retry) = get(&f.app, &f.actor, &location.unwrap(), true).await;
    assert_eq!(status, StatusCode::OK);
    assert!(retry.is_none());
    assert_eq!(failed["state"], "FAILED");
    assert_eq!(failed["error_code"], "COMPARISON_SETUP_REQUIRED");
    assert!(failed["summary"].is_null() && failed["page"].is_null());
}

async fn ready_file(f: &Fixture) -> (Value, Value) {
    let (_, ticket, location, _) = get(&f.app, &f.actor, &prepare(f, Uuid::new_v4()), true).await;
    f.worker.run_once().await.unwrap();
    let (status, ready, _, _) = get(&f.app, &f.actor, &location.unwrap(), true).await;
    assert_eq!(status, StatusCode::OK, "{ready}");
    let file = ready["page"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["kind"] == "document")
        .unwrap()
        .clone();
    (ticket, file)
}
fn raw_path(f: &Fixture, ticket: &Value, file: &Value) -> String {
    format!(
        "/api/v1/proposals/{}/diff/files/{}?snapshot={}",
        f.proposal,
        file["id"].as_str().unwrap(),
        ticket["snapshot_id"].as_str().unwrap()
    )
}
#[sqlx::test(migrations = "../../migrations")]
async fn raw_http_windows_reconstruct_exact_pinned_source_after_later_head_and_closure(
    pool: PgPool,
) {
    let body = format!(
        "{}\r\n<script>before</script>\r\nlast",
        "שָׁלוֹם 👩🏽‍💻 before\t".repeat(200)
    );
    let f = fixture_source(&pool, true, &body, false).await;
    let (ticket, file) = ready_file(&f).await;
    let path = raw_path(&f, &ticket, &file);
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (mut before, mut after) = (String::new(), String::new());
    let mut cursor = json!({"chunk":0,"offset":0});
    let mut pages = 0;
    loop {
        let url = format!(
            "{path}&chunk={}&offset={}&max_bytes=1025",
            cursor["chunk"], cursor["offset"]
        );
        let (status, window, _, retry) = get(&f.app, &f.actor, &url, true).await;
        assert_eq!(status, StatusCode::OK, "{window}");
        assert!(retry.is_none());
        assert_eq!(window["snapshot_id"], ticket["snapshot_id"]);
        assert_eq!(window["file"], file);
        assert_eq!(window["head_sha"], HEAD);
        assert_eq!(window["merge_base_sha"], OLD);
        assert_eq!(window["raw"]["old_sha256"], file["before"]["sha256"]);
        assert_eq!(window["raw"]["new_sha256"], file["after"]["sha256"]);
        assert_eq!(window["raw"]["cursor"], cursor);
        let mut size = 0;
        for segment in window["raw"]["segments"].as_array().unwrap() {
            assert_eq!(segment["old_start_byte"], before.len());
            assert_eq!(segment["new_start_byte"], after.len());
            let a = segment["old_text"].as_str().unwrap();
            let b = segment["new_text"].as_str().unwrap();
            size += a.len() + b.len();
            before.push_str(a);
            after.push_str(b);
        }
        assert!(size <= 1025);
        assert_eq!(window["raw"]["returned_text_bytes"], size);
        pages += 1;
        if pages == 1 {
            // Keep this accepted snapshot while the proposal becomes historical.
            sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
                .bind(f.proposal)
                .bind("4".repeat(40))
                .execute(&pool)
                .await
                .unwrap();
            close_proposal_for_test(&pool, &f).await;
        }
        if window["raw"]["next"].is_null() {
            break;
        }
        assert!(size > 0 && pages < 100);
        cursor = window["raw"]["next"].clone();
    }
    assert!(pages > 1);
    assert_eq!(
        before,
        f.provider
            .text(&sha(OLD), file["before"]["path"].as_str().unwrap())
    );
    assert_eq!(
        after,
        f.provider
            .text(&sha(HEAD), file["after"]["path"].as_str().unwrap())
    );
    // Later windows and historical reads reuse the same private verified pair.
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 2);
    let first = get(&f.app, &f.actor, &format!("{path}&max_bytes=1025"), true)
        .await
        .1;
    let replay = get(&f.app, &f.actor, &format!("{path}&max_bytes=1025"), true)
        .await
        .1;
    assert_eq!(first, replay);
}
#[sqlx::test(migrations = "../../migrations")]
async fn raw_file_queries_require_private_actor_scope_and_bounded_unambiguous_coordinates(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let (ticket, file) = ready_file(&f).await;
    let path = raw_path(&f, &ticket, &file);
    let reads = f.provider.reads.load(Ordering::SeqCst);
    for query in [
        "&max_bytes=0",
        "&max_bytes=65537",
        "&chunk=1025",
        "&offset=2097153",
        "&offset=-1",
        "&chunk=0&chunk=1",
        "&head=other",
        "&snapshot=duplicate",
    ] {
        assert_eq!(
            get(&f.app, &f.actor, &format!("{path}{query}"), true)
                .await
                .0,
            StatusCode::BAD_REQUEST,
            "{query}"
        );
    }
    assert_eq!(
        get(&f.app, &f.actor, path.split('?').next().unwrap(), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&f.app, &f.actor, &path, false).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        get(&f.app, &f.owner, &path, true).await.0,
        StatusCode::NOT_FOUND
    );
    let unknown = path.replace(file["id"].as_str().unwrap(), &"0".repeat(64));
    assert_eq!(
        get(&f.app, &f.actor, &unknown, true).await.0,
        StatusCode::NOT_FOUND
    );
    let foreign = path.replace(
        ticket["snapshot_id"].as_str().unwrap(),
        &Uuid::new_v4().to_string(),
    );
    assert_eq!(
        get(&f.app, &f.actor, &foreign, true).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
    // A syntactically bounded but nonexistent alignment coordinate fails explicitly.
    let invalid = get(&f.app, &f.actor, &format!("{path}&chunk=1024"), true).await;
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    assert_eq!(invalid.1["error"]["code"], "INVALID_COMPARISON_WINDOW");
}
#[sqlx::test(migrations = "../../migrations")]
async fn raw_files_never_serialize_unverified_or_revoked_source_and_preserve_backoff(pool: PgPool) {
    let f = fixture(&pool, true).await;
    let (ticket, file) = ready_file(&f).await;
    let path = raw_path(&f, &ticket, &file);
    for (mode, code, delay) in [
        (2, "COMPARISON_SOURCE_BACKOFF", Some("13")),
        (3, "COMPARISON_EVIDENCE_INVALID", None),
        (4, "COMPARISON_SOURCE_MISSING", None),
    ] {
        f.provider.backoff.store(mode, Ordering::SeqCst);
        let (status, response, _, retry) = get(&f.app, &f.actor, &path, true).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response["error"]["code"], code);
        assert_eq!(retry.as_deref(), delay);
        assert!(!response.to_string().contains("PRIVATE SOURCE SENTINEL"));
        assert!(response.get("raw").is_none());
    }
    f.provider.backoff.store(0, Ordering::SeqCst);
    *f.provider.hook.lock().unwrap() = Some((pool.clone(), f.actor.id));
    let (status, response, _, _) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    assert!(response.get("raw").is_none());
    assert!(!response.to_string().contains("PRIVATE SOURCE SENTINEL"));
}
#[sqlx::test(migrations = "../../migrations")]
async fn raw_reads_keep_pending_states_and_nontext_assets_explicit_without_fetching_media(
    pool: PgPool,
) {
    let f = fixture_source(&pool, true, "before", true).await;
    let (_, ticket, location, _) = get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    let pending = format!(
        "/api/v1/proposals/{}/diff/files/{}?snapshot={}",
        f.proposal,
        "0".repeat(64),
        ticket["snapshot_id"].as_str().unwrap()
    );
    let response = get(&f.app, &f.actor, &pending, true).await;
    assert_eq!(response.0, StatusCode::CONFLICT);
    assert_eq!(response.1["error"]["code"], "COMPARISON_NOT_READY");
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), 0);
    let (base, query) = pending.split_once('?').unwrap();
    assert_eq!(
        get(&f.app, &f.actor, &format!("{base}/readable?{query}"), true)
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        get(
            &f.app,
            &f.actor,
            &format!("{base}/readable/units/0?{query}&side=after"),
            true
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    f.worker.run_once().await.unwrap();
    let ready = get(&f.app, &f.actor, &location.unwrap(), true).await.1;
    let asset = ready["page"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["kind"] == "asset")
        .unwrap();
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, response, _, _) = get(&f.app, &f.actor, &raw_path(&f, &ticket, asset), true).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response["error"]["code"], "COMPARISON_FILE_NOT_TEXT");
    let path = readable_path(&f, &ticket, asset);
    assert_eq!(
        get(&f.app, &f.actor, &path, true).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        get(&f.app, &f.actor, &unit_path(&path, 0, "after"), true)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
}

#[sqlx::test(migrations = "../../migrations")]
async fn warm_raw_windows_never_bypass_current_actor_membership_or_repository_binding(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let (ticket, file) = ready_file(&f).await;
    let path = raw_path(&f, &ticket, &file);
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, original, _, _) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 2);
    // Verified immutable bodies can be served without another provider request.
    f.provider.backoff.store(4, Ordering::SeqCst);
    assert_eq!(get(&f.app, &f.actor, &path, true).await.1, original);
    assert_eq!(
        get(&f.app, &f.owner, &path, true).await.0,
        StatusCode::NOT_FOUND
    );
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)")
        .bind(f.proposal).execute(&pool).await.unwrap();
    let changed = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(changed.0, StatusCode::CONFLICT);
    assert!(changed.1.get("raw").is_none());
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)")
        .bind(f.proposal).execute(&pool).await.unwrap();
    sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .bind("4".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
    close_proposal_for_test(&pool, &f).await;
    assert_eq!(get(&f.app, &f.actor, &path, true).await.1, original);
    sqlx::query("DELETE FROM memberships WHERE organization_id=$1 AND user_id=$2")
        .bind(f.organization)
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    let revoked = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(revoked.0, StatusCode::UNAUTHORIZED);
    assert!(revoked.1.get("raw").is_none());
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 2);
}

fn readable_path(f: &Fixture, ticket: &Value, file: &Value) -> String {
    let raw = raw_path(f, ticket, file);
    let (base, query) = raw.split_once('?').unwrap();
    format!("{base}/readable?{query}")
}
fn unit_path(page: &str, unit: usize, side: &str) -> String {
    let (base, query) = page.split_once('?').unwrap();
    format!("{base}/units/{unit}?{query}&side={side}")
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_http_pages_and_code_windows_keep_exact_frozen_identity_after_closure(
    pool: PgPool,
) {
    let code = "before שָׁלוֹם 👩🏽‍💻 \t".repeat(250);
    let body = format!("<!-- ss:section:SEC-ONE -->\n# Heading\n\n```rust\n{code}\n```\n");
    let f = fixture_source(&pool, true, &body, false).await;
    let (ticket, file) = ready_file(&f).await;
    let path = readable_path(&f, &ticket, &file);
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, metadata, _, _) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{metadata}");
    assert_eq!(metadata["snapshot_id"], ticket["snapshot_id"]);
    assert_eq!(metadata["file"], file);
    assert_eq!(metadata["head_sha"], HEAD);
    assert_eq!(metadata["merge_base_sha"], OLD);
    assert_eq!(
        metadata["page"]["before"]["sha256"],
        file["before"]["sha256"]
    );
    assert_eq!(metadata["page"]["after"]["sha256"], file["after"]["sha256"]);
    assert_eq!(metadata["page"]["ready"], true);
    assert!(!metadata.to_string().contains("שָׁלוֹם"));
    let expected: Vec<_> = metadata["page"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["change"]["id"].clone())
        .collect();
    let mut ids = vec![];
    let mut offset = 0;
    loop {
        let (status, page, _, _) = get(
            &f.app,
            &f.actor,
            &format!("{path}&offset={offset}&limit=1"),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["content_id"], metadata["content_id"]);
        ids.extend(
            page["page"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["change"]["id"].clone()),
        );
        if let Some(next) = page["page"]["next_offset"].as_u64() {
            offset = next;
        } else {
            break;
        }
    }
    assert_eq!(ids, expected);
    let code_unit = metadata["page"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["after"]["kind"] == "code")
        .unwrap()["after"]
        .clone();
    let index = code_unit["index"].as_u64().unwrap() as usize;
    let target = unit_path(&path, index, "after");
    let mut cursor = json!({"event":0,"offset":0});
    let mut text = String::new();
    let mut pages = 0;
    loop {
        let uri = format!(
            "{target}&event={}&offset={}&max_bytes=1025",
            cursor["event"], cursor["offset"]
        );
        let (status, response, _, _) = get(&f.app, &f.actor, &uri, true).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["state"], "READY");
        assert_eq!(response["file"], file);
        assert_eq!(response["head_sha"], HEAD);
        assert_eq!(response["snapshot_id"], ticket["snapshot_id"]);
        assert_eq!(
            response["window"]["unit"]["raw_sha256"],
            code_unit["raw_sha256"]
        );
        assert_eq!(
            response["window"]["document_sha256"],
            file["after"]["sha256"]
        );
        assert!(response["window"]["returned_text_bytes"].as_u64().unwrap() <= 1025);
        for fragment in response["window"]["fragments"].as_array().unwrap() {
            if fragment["event"]["kind"] == "text" {
                text.push_str(fragment["event"]["text"].as_str().unwrap());
            }
        }
        pages += 1;
        if pages == 1 {
            sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
                .bind(f.proposal)
                .bind("4".repeat(40))
                .execute(&pool)
                .await
                .unwrap();
            close_proposal_for_test(&pool, &f).await;
        }
        if response["window"]["next"].is_null() {
            break;
        }
        cursor = response["window"]["next"].clone();
        assert!(pages < 100);
    }
    assert!(pages > 1);
    assert_eq!(text, format!("{}\n", code.replace("before", "edited")));
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 2);
    assert_eq!(get(&f.app, &f.actor, &path, true).await.1, metadata);
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_raw_fallback_keeps_protected_source_and_parser_limits_explicit(pool: PgPool) {
    let f = fixture_source(&pool, true, "<script>alert(1)</script>\n\nbefore", false).await;
    let (ticket, file) = ready_file(&f).await;
    let path = readable_path(&f, &ticket, &file);
    let metadata = get(&f.app, &f.actor, &path, true).await.1;
    let protected = metadata["page"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["after"]["protected_reason"]
                .as_str()
                .is_some_and(|r| r != "FRONT_MATTER")
        })
        .unwrap()["after"]["index"]
        .as_u64()
        .unwrap() as usize;
    for index in [0, protected] {
        let (status, response, _, _) =
            get(&f.app, &f.actor, &unit_path(&path, index, "after"), true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["state"], "RAW_REQUIRED");
        assert_eq!(response["error_code"], "READABLE_PROTECTED_SOURCE");
        assert!(response["window"].is_null());
        assert!(!response.to_string().contains("alert(1)"));
    }
    let body = format!("{}before\n", "a\n\n".repeat(11_000));
    let limited = fixture_source(&pool, true, &body, false).await;
    let (ticket, file) = ready_file(&limited).await;
    let path = readable_path(&limited, &ticket, &file);
    let (status, response, _, _) = get(&limited.app, &limited.actor, &path, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["page"]["ready"], false);
    assert_eq!(response["page"]["before"]["state"], "RAW_REQUIRED");
    assert_eq!(
        response["page"]["after"]["error_code"],
        "READABLE_EVENT_LIMIT"
    );
    assert!(response["page"]["rows"].as_array().unwrap().is_empty());
    let response = get(
        &limited.app,
        &limited.actor,
        &unit_path(&path, 0, "after"),
        true,
    )
    .await
    .1;
    assert_eq!(response["state"], "RAW_REQUIRED");
    assert_eq!(response["error_code"], "READABLE_EVENT_LIMIT");
    assert!(response["unit"].is_null() && response["window"].is_null());
    assert_eq!(
        get(
            &limited.app,
            &limited.actor,
            &raw_path(&limited, &ticket, &file),
            true
        )
        .await
        .0,
        StatusCode::OK
    );
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_atomic_attribute_limits_fall_back_without_silent_truncation(pool: PgPool) {
    let body = format!(
        "before [link](https://example.com/{})\n",
        "x".repeat(40_000)
    );
    let f = fixture_source(&pool, true, &body, false).await;
    let (ticket, file) = ready_file(&f).await;
    let path = unit_path(&readable_path(&f, &ticket, &file), 1, "after");
    let mut cursor = json!({"event":0,"offset":0});
    loop {
        let (status, response, _, _) = get(
            &f.app,
            &f.actor,
            &format!(
                "{path}&event={}&offset={}",
                cursor["event"], cursor["offset"]
            ),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        if response["state"] == "RAW_REQUIRED" {
            assert_eq!(response["error_code"], "READABLE_WINDOW_TOO_LARGE");
            assert!(response["window"].is_null());
            break;
        }
        let next = response["window"]["next"].clone();
        assert!(next.is_object() && next != cursor);
        cursor = next;
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_creation_and_deletion_keep_absent_sides_distinct_from_raw_required(pool: PgPool) {
    let f = fixture_options(&pool, true, "before", false, None, true).await;
    let (_, ticket, location, _) = get(&f.app, &f.actor, &prepare(&f, Uuid::new_v4()), true).await;
    f.worker.run_once().await.unwrap();
    let ready = get(&f.app, &f.actor, &location.unwrap(), true).await.1;
    for (name, absent, present) in [
        ("docs/added.md", "before", "after"),
        ("docs/deleted.md", "after", "before"),
    ] {
        let file = ready["page"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["before"]["path"] == name || file["after"]["path"] == name)
            .unwrap();
        let path = readable_path(&f, &ticket, file);
        let (status, metadata, _, _) = get(&f.app, &f.actor, &path, true).await;
        assert_eq!(status, StatusCode::OK, "{metadata}");
        assert_eq!(metadata["page"][absent]["state"], "ABSENT");
        assert_eq!(metadata["page"][present]["state"], "READY");
        let response = get(&f.app, &f.actor, &unit_path(&path, 0, absent), true)
            .await
            .1;
        assert_eq!(response["state"], "ABSENT");
        assert!(response["window"].is_null() && response["unit"].is_null());
        let response = get(&f.app, &f.actor, &unit_path(&path, 1, present), true)
            .await
            .1;
        assert_eq!(response["state"], "READY", "{response}");
        assert!(response["window"].is_object());
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_queries_and_warm_results_require_current_private_actor_and_binding(pool: PgPool) {
    let f = fixture(&pool, true).await;
    let (ticket, file) = ready_file(&f).await;
    let path = readable_path(&f, &ticket, &file);
    let unit = unit_path(&path, 1, "after");
    let reads = f.provider.reads.load(Ordering::SeqCst);
    for suffix in [
        "&offset=20005",
        "&limit=101",
        "&limit=0",
        "&head=other",
        "&offset=0&offset=1",
    ] {
        assert_eq!(
            get(&f.app, &f.actor, &format!("{path}{suffix}"), true)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    for suffix in [
        "&event=96001",
        "&offset=8388609",
        "&offset=-1",
        "&event=0&event=1",
        "&max_bytes=1023",
        "&commit=other",
    ] {
        assert_eq!(
            get(&f.app, &f.actor, &format!("{unit}{suffix}"), true)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        get(
            &f.app,
            &f.actor,
            &unit.replace("side=after", "side=AFTER"),
            true
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&f.app, &f.actor, &unit.replace("&side=after", ""), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    for url in [&path, &unit] {
        assert_eq!(
            get(&f.app, &f.actor, url, false).await.0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            get(&f.app, &f.owner, url, true).await.0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
    assert_eq!(get(&f.app, &f.actor, &path, true).await.0, StatusCode::OK);
    assert_eq!(get(&f.app, &f.actor, &unit, true).await.0, StatusCode::OK);
    sqlx::query("UPDATE repositories SET installation_id='8' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)")
        .bind(f.proposal).execute(&pool).await.unwrap();
    for url in [&path, &unit] {
        assert_eq!(
            get(&f.app, &f.actor, url, true).await.0,
            StatusCode::CONFLICT
        );
    }
    sqlx::query("UPDATE repositories SET installation_id='7' WHERE id=(SELECT repository_id FROM proposals WHERE id=$1)")
        .bind(f.proposal).execute(&pool).await.unwrap();
    sqlx::query("DELETE FROM memberships WHERE organization_id=$1 AND user_id=$2")
        .bind(f.organization)
        .bind(f.actor.id)
        .execute(&pool)
        .await
        .unwrap();
    for url in [&path, &unit] {
        assert_eq!(
            get(&f.app, &f.actor, url, true).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 2);
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_processing_rechecks_authorization_after_cpu_before_exposing_any_response(
    pool: PgPool,
) {
    for unit in [false, true] {
        let f = fixture_options(
            &pool,
            true,
            "PRIVATE SOURCE SENTINEL before",
            false,
            Some(6),
            false,
        )
        .await;
        let (ticket, file) = ready_file(&f).await;
        let path = readable_path(&f, &ticket, &file);
        let path = if unit {
            unit_path(&path, 1, "after")
        } else {
            path
        };
        let (status, response, _, _) = get(&f.app, &f.actor, &path, true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
        assert_eq!(f.file_resolves.load(Ordering::SeqCst), 6);
        assert!(!response.to_string().contains("PRIVATE SOURCE SENTINEL"));
        assert!(response.get("page").is_none() && response.get("window").is_none());
    }
}
#[sqlx::test(migrations = "../../migrations")]
async fn readable_cpu_capacity_and_source_failures_keep_retry_and_failure_states_explicit(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let (ticket, file) = ready_file(&f).await;
    let path = readable_path(&f, &ticket, &file);
    f.provider.backoff.store(2, Ordering::SeqCst);
    let (status, response, _, retry) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response["error"]["code"], "COMPARISON_SOURCE_BACKOFF");
    assert_eq!(retry.as_deref(), Some("13"));
    f.provider.backoff.store(3, Ordering::SeqCst);
    let (status, response, _, _) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response["error"]["code"], "COMPARISON_EVIDENCE_INVALID");
    f.provider.backoff.store(0, Ordering::SeqCst);
    let held = f.slots.clone().acquire_many_owned(2).await.unwrap();
    let (status, response, _, retry) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response["error"]["code"], "COMPARISON_BUSY");
    assert_eq!(retry.as_deref(), Some("2"));
    let reads = f.provider.reads.load(Ordering::SeqCst);
    drop(held);
    assert_eq!(get(&f.app, &f.actor, &path, true).await.0, StatusCode::OK);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
}

async fn image_response(
    app: &Router,
    user: &User,
    uri: &str,
    bound: bool,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder()
        .uri(uri)
        .header("Cookie", format!("specspace-session={}", user.token));
    if bound {
        request = request.header("X-Expected-Actor", user.id.to_string());
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    assert_eq!(headers["cache-control"], "no-store");
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, headers, body)
}
async fn ready_image(f: &Fixture) -> (Value, Value, String) {
    let (ticket, _) = ready_file(f).await;
    let path = format!(
        "/api/v1/proposals/{}/diff?snapshot={}",
        f.proposal,
        ticket["snapshot_id"].as_str().unwrap()
    );
    let (_, ready, _, _) = get(&f.app, &f.actor, &path, true).await;
    let file = ready["page"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| {
            file["kind"] == "asset"
                && file["after"]["path"]
                    .as_str()
                    .is_some_and(|p| p.len() == 75)
        })
        .unwrap()
        .clone();
    let uri = format!(
        "/api/v1/proposals/{}/diff/files/{}/image?snapshot={}&side=after",
        f.proposal,
        file["id"].as_str().unwrap(),
        ticket["snapshot_id"].as_str().unwrap()
    );
    (ticket, file, uri)
}
#[sqlx::test(migrations = "../../migrations")]
async fn comparison_image_returns_only_verified_pixels_with_private_snapshot_and_body_evidence(
    pool: PgPool,
) {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    let f = fixture_source(&pool, true, "before", true).await;
    let (ticket, file, path) = ready_image(&f).await;
    sqlx::query("UPDATE proposals SET head_sha=$2,version=version+1 WHERE id=$1")
        .bind(f.proposal)
        .bind("4".repeat(40))
        .execute(&pool)
        .await
        .unwrap();
    close_proposal_for_test(&pool, &f).await;
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, headers, body) = image_response(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(headers["content-type"], "image/png");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(body.starts_with(b"\x89PNG\r\n\x1a\n"));
    let evidence: Value = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(headers["X-Comparison-Image"].as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(evidence["actor_id"], f.actor.id.to_string());
    assert_eq!(evidence["snapshot_id"], ticket["snapshot_id"]);
    assert_eq!(evidence["file_id"], file["id"]);
    assert_eq!(evidence["head_sha"], HEAD);
    assert_eq!(evidence["merge_base_sha"], OLD);
    assert_eq!(evidence["source_blob_oid"], file["after"]["blob_oid"]);
    assert_eq!(evidence["source_bytes"], file["after"]["bytes"]);
    assert_eq!(
        evidence["source_sha256"],
        file["after"]["path"].as_str().unwrap()[7..71]
    );
    assert_eq!(
        evidence["display_sha256"],
        format!("{:x}", Sha256::digest(&body))
    );
    assert_eq!(evidence["display_bytes"], body.len());
    assert_eq!(evidence["width"], 1);
    assert_eq!(evidence["height"], 1);
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads + 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn comparison_image_rejects_foreign_snapshots_missing_sides_unbound_actors_and_ambiguous_queries(
    pool: PgPool,
) {
    let f = fixture_source(&pool, true, "before", true).await;
    let (_, _, path) = ready_image(&f).await;
    let reads = f.provider.reads.load(Ordering::SeqCst);
    assert_eq!(
        image_response(&f.app, &f.actor, &path, false).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        image_response(&f.app, &f.owner, &path, true).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        image_response(
            &f.app,
            &f.actor,
            &path.replace("side=after", "side=before"),
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    for query in ["&side=before", "&head=other", "&snapshot=duplicate"] {
        let (status, headers, _) =
            image_response(&f.app, &f.actor, &format!("{path}{query}"), true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(!headers.contains_key("X-Comparison-Image"));
    }
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
}
#[sqlx::test(migrations = "../../migrations")]
async fn comparison_image_never_returns_unverified_or_revoked_pixels_and_preserves_backoff(
    pool: PgPool,
) {
    let f = fixture_source(&pool, true, "before", true).await;
    let (_, _, path) = ready_image(&f).await;
    for mode in [2, 3, 4] {
        f.provider.backoff.store(mode, Ordering::SeqCst);
        let (status, headers, body) = image_response(&f.app, &f.actor, &path, true).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!headers.contains_key("X-Comparison-Image"));
        assert!(serde_json::from_slice::<Value>(&body).is_ok());
        if mode == 2 {
            assert_eq!(headers["retry-after"], "13");
        }
    }
    f.provider.backoff.store(0, Ordering::SeqCst);
    *f.provider.hook.lock().unwrap() = Some((pool.clone(), f.actor.id));
    let (_, headers, body) = image_response(&f.app, &f.actor, &path, true).await;
    assert!(!headers.contains_key("X-Comparison-Image"));
    assert!(!body.starts_with(b"\x89PNG"));
}
#[sqlx::test(migrations = "../../migrations")]
async fn comparison_image_final_authorization_occurs_after_decode_before_response_publication(
    pool: PgPool,
) {
    let f = fixture_options(&pool, true, "before", true, Some(5), false).await;
    let (_, _, path) = ready_image(&f).await;
    let (status, headers, body) = image_response(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!headers.contains_key("X-Comparison-Image"));
    assert!(!body.starts_with(b"\x89PNG"));
    assert_eq!(f.file_resolves.load(Ordering::SeqCst), 5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn file_locator_uses_private_snapshot_identity_and_excludes_offset_or_preparation_queries(
    pool: PgPool,
) {
    let f = fixture(&pool, true).await;
    let (ticket, _) = ready_file(&f).await;
    let snapshot = ticket["snapshot_id"].as_str().unwrap();
    let root = format!("/api/v1/proposals/{}/diff?snapshot={snapshot}", f.proposal);
    let (_, ready, _, _) = get(&f.app, &f.actor, &root, true).await;
    let file = ready["page"]["files"][2]["id"].as_str().unwrap();
    let path = format!("{root}&file={file}&limit=1");
    let reads = f.provider.reads.load(Ordering::SeqCst);
    let (status, response, _, _) = get(&f.app, &f.actor, &path, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response["page"]["offset"], 2);
    assert_eq!(response["page"]["files"][0]["id"], file);
    assert_eq!(
        get(&f.app, &f.owner, &path, true).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&f.app, &f.actor, &format!("{path}&offset=0"), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&f.app, &f.actor, &format!("{path}&file={file}"), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(
            &f.app,
            &f.actor,
            &format!("{root}&file={}", "9".repeat(64)),
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let prepare = format!("{}&file={file}", prepare(&f, Uuid::new_v4()));
    assert_eq!(
        get(&f.app, &f.actor, &prepare, true).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(f.provider.reads.load(Ordering::SeqCst), reads);
}
#[sqlx::test(migrations = "../../migrations")]
async fn named_readable_row_restores_a_later_page_and_cannot_follow_another_file_or_source_pair(
    pool: PgPool,
) {
    let body = (0..80)
        .map(|n| format!("Paragraph {n} before.\n\n"))
        .collect::<String>();
    let f = fixture_source(&pool, true, &body, false).await;
    let (ticket, file) = ready_file(&f).await;
    let path = readable_path(&f, &ticket, &file);
    let (status, page, _, _) = get(&f.app, &f.actor, &format!("{path}&offset=50"), true).await;
    assert_eq!(status, StatusCode::OK);
    let row = page["page"]["rows"][10]["change"]["id"].as_str().unwrap();
    let target = format!("{path}&row={row}&limit=10");
    let (status, located, _, _) = get(&f.app, &f.actor, &target, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(located["page"]["offset"], 60);
    assert!(
        located["page"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["change"]["id"] == row)
    );
    assert_eq!(
        get(&f.app, &f.actor, &format!("{target}&offset=0"), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(&f.app, &f.actor, &format!("{target}&row={row}"), true)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(
            &f.app,
            &f.actor,
            &format!("{path}&row={}", "9".repeat(64)),
            true
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(&f.app, &f.owner, &target, true).await.0,
        StatusCode::NOT_FOUND
    );
    let root = format!(
        "/api/v1/proposals/{}/diff?snapshot={}",
        f.proposal,
        ticket["snapshot_id"].as_str().unwrap()
    );
    let (_, ready, _, _) = get(&f.app, &f.actor, &root, true).await;
    let other = ready["page"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] != file["id"])
        .unwrap();
    let other_path = format!("{}&row={row}", readable_path(&f, &ticket, other));
    assert_eq!(
        get(&f.app, &f.actor, &other_path, true).await.0,
        StatusCode::NOT_FOUND
    );
}
