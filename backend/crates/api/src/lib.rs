mod ai_bundle_exports;
mod ai_imports;
pub mod auth;
mod base_update;
mod check_operations;
pub mod comparisons;
pub mod contract;
pub mod creation_context;
mod delivery;
mod development_repositories;
pub mod discussions;
pub mod drafts;
pub mod editor;
mod external_export_policy;
mod github_webhooks;
mod merge;
mod merge_history;
mod native_enforcement;
pub mod official_reviews;
mod product_questions;
pub mod proposal_content;
mod proposal_lifecycle;
pub mod proposal_reads;
pub mod proposals;
mod ref_refresh;
mod restoration_preview;
mod restoration_proposal;
pub mod review_configuration;
mod review_readiness;
mod review_visits;
pub mod reviews;
pub mod saves;
pub mod specification;
mod unit_approvals;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde::Serialize;
use specspace_application::draft::DraftRetention;
use specspace_application::native_enforcement::EnforcementProviderFactory;
use specspace_application::pr_conversations::PrConversationProviderFactory;
use specspace_application::pr_lifecycle::PrLifecycleProviderFactory;
use specspace_application::pr_sync::{PrMergeProviderFactory, PrProviderFactory};
use specspace_application::proposal_reader::ProposalReader;
use specspace_application::reader::{BookProviderFactory, BookReader};
use specspace_application::review_check_publication::{
    CheckProviderFactory, RequiredCheckProviderFactory,
};
use specspace_application::review_preparation::ReviewPreparer;
use specspace_application::{
    comparison_file::ComparisonFileReader,
    comparison_reader::{BoundProviderFactory, ComparisonReader},
};
use specspace_git_adapter::app_auth::GitHubAppKey;
use specspace_infrastructure::authorization::PgProposalReadAuthorization;
use specspace_infrastructure::comparison_authorization::PgComparisonAuthorization;
use specspace_infrastructure::drafts::PgDrafts;
use specspace_infrastructure::oidc::Oidc;
use specspace_infrastructure::{authorization::PgReadAuthorization, github_source::PgGitHubSource};
use specspace_infrastructure::{
    comparison_worker::ComparisonWorker,
    comparisons::{ComparisonStoreError, PgComparisons},
};
use specspace_infrastructure::{
    index_worker::{GitIndexSource, IndexSource, IndexWorker},
    proposal_worker::ProposalWorker,
    provisioning::{PgProvisioning, ProvisionError},
    search_index::{IndexError, PgSearchIndex},
};
use specspace_infrastructure::{
    pr_sync::{PgPrSync, PrSyncStoreError},
    pr_sync_worker::PrSyncWorker,
};
use specspace_infrastructure::{
    review_authorization::PgReviewAuthorization,
    review_snapshots::PgReviewSnapshots,
    review_submissions::{PgReviewSubmissions, SubmissionError},
    review_worker::ReviewWorker,
};
use specspace_infrastructure::{
    review_check_worker::ReviewCheckWorker,
    review_checks::{CheckStoreError, PgReviewChecks},
};
use specspace_infrastructure::{
    save_worker::SaveWorker,
    saves::{PgSaves, SaveJournalError},
};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct AppState {
    pub database: PgPool,
    pub merges: Arc<specspace_infrastructure::merges::PgMerges>,
    pub base_updates: Arc<specspace_infrastructure::base_updates::PgBaseUpdates>,
    pub oidc: Option<Arc<Oidc>>,
    pub cookies: auth::CookiePolicy,
    pub books: Arc<BookReader>,
    pub proposal_books: Arc<ProposalReader>,
    pub comparisons: Arc<ComparisonReader>,
    pub comparison_jobs: Arc<PgComparisons>,
    pub comparison_files: Arc<ComparisonFileReader>,
    pub review_files: Arc<ComparisonFileReader>,
    pub review_visits: Arc<specspace_infrastructure::review_visits::PgReviewVisits>,
    pub review_submissions: Arc<PgReviewSubmissions>,
    pub review_snapshots: Arc<PgReviewSnapshots>,
    pub pr_sync: Arc<PgPrSync>,
    pub review_checks: Arc<PgReviewChecks>,
    pub official_reviews: Arc<specspace_infrastructure::official_reviews::PgOfficialReviews>,
    pub unit_approvals: Arc<specspace_infrastructure::unit_approvals::PgUnitApprovals>,
    pub discussions: Arc<specspace_infrastructure::discussions::PgDiscussions>,
    pr_source: Arc<dyn PrProviderFactory>,
    pr_merge_source: Arc<dyn PrMergeProviderFactory>,
    pr_lifecycle_source: Arc<dyn PrLifecycleProviderFactory>,
    pr_conversation_source: Arc<dyn PrConversationProviderFactory>,
    development_repository_resolver:
        Arc<dyn specspace_application::delivery::DevelopmentRepositoryResolver>,
    development_repository_registrar:
        Arc<dyn specspace_application::delivery::DevelopmentRepositoryRegistrar>,
    check_source: Arc<dyn CheckProviderFactory>,
    required_check_source: Arc<dyn RequiredCheckProviderFactory>,
    enforcement_source: Arc<dyn EnforcementProviderFactory>,
    pub enforcement_slots: Arc<tokio::sync::Semaphore>,
    bound_source: Arc<dyn BoundProviderFactory>,
    review_preparer: Arc<ReviewPreparer>,
    pub drafts: Arc<PgDrafts>,
    pub search_index: Arc<PgSearchIndex>,
    pub saves: Arc<PgSaves>,
    index_source: Arc<dyn IndexSource>,
    book_source: Arc<dyn BookProviderFactory>,
    pub(crate) bundle_storage: Option<specspace_infrastructure::bundle_storage::BundleStorage>,
    pub(crate) bundle_objects:
        Option<Arc<dyn specspace_infrastructure::bundle_storage::BundleObjectStore>>,
    provisioning: Arc<PgProvisioning>,
    pub render_slots: Arc<tokio::sync::Semaphore>,
    github_webhooks: Option<Arc<github_webhooks::Receiver>>,
}

impl AppState {
    pub fn new(database: PgPool) -> Self {
        let source = Arc::new(PgGitHubSource::new(database.clone(), None));
        let search_index = Arc::new(PgSearchIndex::new(database.clone()));
        let books = Arc::new(
            BookReader::new(
                Arc::new(PgReadAuthorization::new(database.clone())),
                source.clone(),
            )
            .with_history(search_index.clone()),
        );
        let index_source = Arc::new(GitIndexSource::new(
            database.clone(),
            source.clone(),
            Some(books.clone()),
        ));
        let provisioning = Arc::new(PgProvisioning::new(database.clone()));
        let proposal_books = Arc::new(ProposalReader::new(
            Arc::new(PgProposalReadAuthorization::new(database.clone())),
            Arc::new(PgReadAuthorization::new(database.clone())),
            source.clone(),
        ));
        let comparisons = Arc::new(
            ComparisonReader::new(
                Arc::new(PgComparisonAuthorization::new(database.clone())),
                source.clone(),
                std::time::Duration::from_secs(900),
            )
            .expect("fixed comparison timeout is valid"),
        );
        let comparison_jobs = Arc::new(PgComparisons::new(database.clone()));
        let comparison_files = Arc::new(
            ComparisonFileReader::new(
                comparison_jobs.clone(),
                source.clone(),
                std::time::Duration::from_secs(60),
            )
            .expect("fixed file-read timeout is valid"),
        );
        let review_files = Arc::new(comparison_files.with_authorization(Arc::new(
            specspace_infrastructure::review_files::PgReviewFileAuthorization::new(
                database.clone(),
            ),
        )));
        let review_visits = source_visits(database.clone(), review_files.clone());
        let review_preparer =
            review_preparer(database.clone(), comparisons.clone(), source.clone());
        let merges = Arc::new(specspace_infrastructure::merges::PgMerges::new(
            database.clone(),
        ));
        let base_updates = Arc::new(specspace_infrastructure::base_updates::PgBaseUpdates::new(
            database.clone(),
        ));
        Self {
            comparison_jobs,
            comparison_files,
            review_files,
            review_visits,
            comparisons,
            review_preparer,
            review_submissions: Arc::new(PgReviewSubmissions::new(database.clone())),
            review_snapshots: Arc::new(PgReviewSnapshots::new(database.clone())),
            pr_sync: Arc::new(PgPrSync::new(database.clone())),
            review_checks: Arc::new(PgReviewChecks::new(database.clone(), source.clone())),
            check_source: source.clone(),
            required_check_source: source.clone(),
            enforcement_source: source.clone(),
            enforcement_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            official_reviews: Arc::new(
                specspace_infrastructure::official_reviews::PgOfficialReviews::new(
                    database.clone(),
                ),
            ),
            discussions: Arc::new(specspace_infrastructure::discussions::PgDiscussions::new(
                database.clone(),
            )),
            unit_approvals: Arc::new(
                specspace_infrastructure::unit_approvals::PgUnitApprovals::new(database.clone()),
            ),
            pr_source: source.clone(),
            pr_merge_source: source.clone(),
            pr_lifecycle_source: source.clone(),
            pr_conversation_source: source.clone(),
            development_repository_resolver: source.clone(),
            development_repository_registrar: source.clone(),
            bound_source: source.clone(),
            saves: Arc::new(PgSaves::new(database.clone())),
            drafts: Arc::new(PgDrafts::new(database.clone(), None)),
            database,
            merges,
            base_updates,
            oidc: None,
            cookies: auth::CookiePolicy::unconfigured(),
            books,
            proposal_books,
            search_index,
            index_source,
            book_source: source,
            bundle_storage: None,
            bundle_objects: None,
            provisioning,
            render_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            github_webhooks: None,
        }
    }

    pub fn configure_github(&mut self, key: GitHubAppKey) {
        let source = Arc::new(PgGitHubSource::new(
            self.database.clone(),
            Some(Arc::new(key)),
        ));
        self.configure_pr_source(source.clone());
        self.configure_pr_merge_source(source.clone());
        self.configure_pr_lifecycle_source(source.clone());
        self.configure_pr_conversation_source(source.clone());
        self.configure_development_repository_resolver(source.clone());
        self.configure_development_repository_registrar(source.clone());
        self.configure_check_source(source.clone());
        self.configure_required_check_source(source.clone());
        self.configure_enforcement_source(source.clone());
        self.configure_comparison_source(source.clone());
        self.configure_book_source(source);
    }

    /// Comparison/review sources must support frozen connection settings;
    /// an unbound book source is never silently reused for this capability.
    pub fn configure_comparison_source(&mut self, source: Arc<dyn BoundProviderFactory>) {
        self.bound_source = source.clone();
        self.review_checks = Arc::new(PgReviewChecks::new(self.database.clone(), source.clone()));
        self.comparison_files = Arc::new(
            ComparisonFileReader::new(
                self.comparison_jobs.clone(),
                source.clone(),
                std::time::Duration::from_secs(60),
            )
            .expect("fixed file-read timeout is valid"),
        );
        self.review_files = Arc::new(self.comparison_files.with_authorization(Arc::new(
            specspace_infrastructure::review_files::PgReviewFileAuthorization::new(
                self.database.clone(),
            ),
        )));
        self.review_visits = source_visits(self.database.clone(), self.review_files.clone());
        self.comparisons = Arc::new(
            ComparisonReader::new(
                Arc::new(PgComparisonAuthorization::new(self.database.clone())),
                source.clone(),
                std::time::Duration::from_secs(900),
            )
            .expect("fixed comparison timeout is valid"),
        );
        self.review_preparer =
            review_preparer(self.database.clone(), self.comparisons.clone(), source);
    }

    pub fn configure_draft_retention(&mut self, retention: DraftRetention) {
        self.drafts = Arc::new(PgDrafts::new(self.database.clone(), Some(retention)));
    }

    /// Reader and background indexer must use the same configured source/cache.
    pub fn configure_book_source(&mut self, source: Arc<dyn BookProviderFactory>) {
        self.book_source = source.clone();
        self.proposal_books = Arc::new(ProposalReader::new(
            Arc::new(PgProposalReadAuthorization::new(self.database.clone())),
            Arc::new(PgReadAuthorization::new(self.database.clone())),
            source.clone(),
        ));
        self.books = Arc::new(
            BookReader::new(
                Arc::new(PgReadAuthorization::new(self.database.clone())),
                source.clone(),
            )
            .with_history(self.search_index.clone()),
        );
        self.index_source = Arc::new(GitIndexSource::new(
            self.database.clone(),
            source,
            Some(self.books.clone()),
        ));
    }

    pub fn comparison_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ComparisonWorker, ComparisonStoreError> {
        ComparisonWorker::new(
            self.comparison_jobs.clone(),
            self.comparisons.clone(),
            timeout,
        )
    }
    pub fn review_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ReviewWorker, SubmissionError> {
        ReviewWorker::new(
            self.review_submissions.clone(),
            self.review_snapshots.clone(),
            self.review_preparer.clone(),
            timeout,
        )
    }
    pub fn configure_check_source(&mut self, source: Arc<dyn CheckProviderFactory>) {
        self.check_source = source;
    }
    pub fn configure_required_check_source(
        &mut self,
        source: Arc<dyn RequiredCheckProviderFactory>,
    ) {
        self.required_check_source = source;
    }
    pub fn required_check_provider_factory(&self) -> Arc<dyn RequiredCheckProviderFactory> {
        self.required_check_source.clone()
    }
    pub fn bound_source(&self) -> Arc<dyn BoundProviderFactory> {
        self.bound_source.clone()
    }
    pub async fn restoration_provider(
        &self,
        repository: Uuid,
    ) -> Result<Arc<dyn specspace_git_adapter::GitProvider>, specspace_application::book::BookError>
    {
        self.book_source.provider(repository).await
    }
    pub fn pr_merge_read_source(&self) -> Arc<dyn PrProviderFactory> {
        self.pr_source.clone()
    }
    pub fn enforcement_factory(&self) -> Arc<dyn EnforcementProviderFactory> {
        self.enforcement_source.clone()
    }
    pub fn required_check_factory(&self) -> Arc<dyn RequiredCheckProviderFactory> {
        self.required_check_source.clone()
    }
    pub fn merge_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<
        specspace_infrastructure::merges::MergeWorker,
        specspace_infrastructure::merges::MergeStoreError,
    > {
        specspace_infrastructure::merges::MergeWorker::new(
            self.merges.clone(),
            specspace_infrastructure::merges::MergeWorkerProviders {
                refs: self.bound_source.clone(),
                prs: self.pr_source.clone(),
                merge: self.pr_merge_source.clone(),
                enforcement: self.enforcement_source.clone(),
                checks: self.required_check_source.clone(),
                lifecycle: self.pr_lifecycle_source.clone(),
            },
            timeout,
        )
    }

    pub fn base_update_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<
        specspace_infrastructure::base_updates::BaseUpdateWorker,
        specspace_infrastructure::base_updates::BaseUpdateError,
    > {
        specspace_infrastructure::base_updates::BaseUpdateWorker::new(
            self.base_updates.clone(),
            self.bound_source.clone(),
            timeout,
        )
    }

    pub fn configure_enforcement_source(&mut self, source: Arc<dyn EnforcementProviderFactory>) {
        self.enforcement_source = source;
    }
    pub fn review_check_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ReviewCheckWorker, CheckStoreError> {
        ReviewCheckWorker::new(
            self.review_checks.clone(),
            self.check_source.clone(),
            timeout,
        )
    }
    pub fn ref_synchronizer(&self) -> specspace_infrastructure::ref_sync::ProposalRefSynchronizer {
        specspace_infrastructure::ref_sync::ProposalRefSynchronizer::new(
            self.database.clone(),
            self.bound_source.clone(),
        )
    }
    pub fn configure_pr_source(&mut self, source: Arc<dyn PrProviderFactory>) {
        self.pr_source = source;
    }
    pub fn configure_pr_merge_source(&mut self, source: Arc<dyn PrMergeProviderFactory>) {
        self.pr_merge_source = source;
    }
    pub fn pr_merge_provider_factory(&self) -> Arc<dyn PrMergeProviderFactory> {
        self.pr_merge_source.clone()
    }
    pub fn configure_pr_lifecycle_source(&mut self, source: Arc<dyn PrLifecycleProviderFactory>) {
        self.pr_lifecycle_source = source;
    }
    pub fn pr_lifecycle_provider_factory(&self) -> Arc<dyn PrLifecycleProviderFactory> {
        self.pr_lifecycle_source.clone()
    }
    pub fn configure_pr_conversation_source(
        &mut self,
        source: Arc<dyn PrConversationProviderFactory>,
    ) {
        self.pr_conversation_source = source;
    }
    pub fn discussion_provider_sync(
        &self,
    ) -> specspace_infrastructure::discussion_provider_sync::DiscussionProviderSync {
        specspace_infrastructure::discussion_provider_sync::DiscussionProviderSync::new(
            self.database.clone(),
            self.pr_conversation_source.clone(),
        )
    }
    pub fn provider_conversation_sync(
        &self,
    ) -> specspace_infrastructure::provider_conversation_sync::ProviderConversationSync {
        specspace_infrastructure::provider_conversation_sync::ProviderConversationSync::new(
            self.database.clone(),
            self.pr_conversation_source.clone(),
        )
    }
    pub fn configure_development_repository_resolver(
        &mut self,
        source: Arc<dyn specspace_application::delivery::DevelopmentRepositoryResolver>,
    ) {
        self.development_repository_resolver = source;
    }
    pub fn configure_development_repository_registrar(
        &mut self,
        source: Arc<dyn specspace_application::delivery::DevelopmentRepositoryRegistrar>,
    ) {
        self.development_repository_registrar = source;
    }
    pub fn development_repository_registrar(
        &self,
    ) -> Arc<dyn specspace_application::delivery::DevelopmentRepositoryRegistrar> {
        self.development_repository_registrar.clone()
    }
    pub fn development_repository_resolver(
        &self,
    ) -> Arc<dyn specspace_application::delivery::DevelopmentRepositoryResolver> {
        self.development_repository_resolver.clone()
    }
    pub fn pr_lifecycle_observer(
        &self,
    ) -> specspace_infrastructure::pr_lifecycle::PrLifecycleObserver {
        specspace_infrastructure::pr_lifecycle::PrLifecycleObserver::new(
            self.database.clone(),
            self.pr_lifecycle_source.clone(),
            self.bound_source.clone(),
        )
    }
    pub fn provider_workflow_dispatcher(
        &self,
    ) -> specspace_infrastructure::pr_lifecycle::ProviderWorkflowDispatcher {
        specspace_infrastructure::pr_lifecycle::ProviderWorkflowDispatcher::new(
            self.database.clone(),
        )
    }
    pub fn pr_sync_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<PrSyncWorker, PrSyncStoreError> {
        PrSyncWorker::new(
            self.pr_sync.clone(),
            self.bound_source.clone(),
            self.pr_source.clone(),
            timeout,
        )
    }

    pub fn index_worker(&self, timeout: std::time::Duration) -> Result<IndexWorker, IndexError> {
        IndexWorker::new(
            self.search_index.clone(),
            self.index_source.clone(),
            timeout,
        )
    }

    pub fn proposal_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ProposalWorker, ProvisionError> {
        ProposalWorker::new(self.provisioning.clone(), self.book_source.clone(), timeout)
    }
    pub fn bundle_storage_configured(&self) -> bool {
        self.bundle_objects.is_some()
    }

    pub fn configure_bundle_storage(
        &mut self,
        storage: specspace_infrastructure::bundle_storage::BundleStorage,
    ) {
        self.bundle_objects = Some(Arc::new(storage.clone()));
        self.bundle_storage = Some(storage);
    }

    #[cfg(feature = "postgres-tests")]
    pub fn configure_bundle_objects_for_tests(
        &mut self,
        storage: Arc<dyn specspace_infrastructure::bundle_storage::BundleObjectStore>,
    ) {
        self.bundle_objects = Some(storage);
    }

    pub fn ai_bundle_worker(
        &self,
    ) -> Result<specspace_infrastructure::ai_bundle_worker::AiBundleWorker, &'static str> {
        let storage = self
            .bundle_storage
            .clone()
            .ok_or("OBJECT_STORAGE_NOT_CONFIGURED")?;
        Ok(
            specspace_infrastructure::ai_bundle_worker::AiBundleWorker::new(
                Arc::new(specspace_infrastructure::ai_bundles::PgAiBundles::new(
                    self.database.clone(),
                )),
                self.books.clone(),
                storage,
            ),
        )
    }
    pub fn ai_import_cleanup_worker(
        &self,
    ) -> Result<specspace_infrastructure::ai_import_cleanup::AiImportCleanup, &'static str> {
        let storage = self
            .bundle_storage
            .clone()
            .ok_or("OBJECT_STORAGE_NOT_CONFIGURED")?;
        Ok(
            specspace_infrastructure::ai_import_cleanup::AiImportCleanup::new(
                Arc::new(specspace_infrastructure::ai_bundles::PgAiBundles::new(
                    self.database.clone(),
                )),
                storage,
            ),
        )
    }

    pub fn save_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<SaveWorker, SaveJournalError> {
        SaveWorker::new(self.saves.clone(), self.book_source.clone(), timeout)
    }

    pub fn restoration_worker(
        &self,
        timeout: std::time::Duration,
    ) -> Result<
        specspace_infrastructure::restoration_worker::RestorationWorker,
        specspace_infrastructure::restorations::RestorationJournalError,
    > {
        specspace_infrastructure::restoration_worker::RestorationWorker::new(
            Arc::new(specspace_infrastructure::restorations::PgRestorations::new(
                self.database.clone(),
            )),
            self.book_source.clone(),
            timeout,
        )
    }
}

fn source_visits(
    database: PgPool,
    files: Arc<ComparisonFileReader>,
) -> Arc<specspace_infrastructure::review_visits::PgReviewVisits> {
    Arc::new(
        specspace_infrastructure::review_visits::PgReviewVisits::new(
            database.clone(),
            Arc::new(
                specspace_application::comparison_file::review_unit::ReviewUnitReader::new(
                    files,
                    Arc::new(
                        specspace_infrastructure::review_files::PgReviewUnitAuthorization::new(
                            database,
                        ),
                    ),
                ),
            ),
        ),
    )
}
fn review_preparer(
    database: PgPool,
    comparisons: Arc<ComparisonReader>,
    source: Arc<dyn BoundProviderFactory>,
) -> Arc<ReviewPreparer> {
    Arc::new(
        ReviewPreparer::new(
            Arc::new(PgReviewAuthorization::new(database)),
            comparisons,
            source,
            std::time::Duration::from_secs(900),
        )
        .expect("fixed review timeout is valid"),
    )
}

#[derive(Serialize, utoipa::ToSchema)]
struct Health {
    status: &'static str,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ErrorBody {
    pub error: ApiError,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct ApiError {
    pub code: &'static str,
    pub message_he: &'static str,
    pub trace_id: Uuid,
    pub retryable: bool,
    pub field_errors: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .merge(auth::routes())
        .merge(base_update::routes())
        .merge(github_webhooks::routes())
        .merge(development_repositories::routes())
        .merge(external_export_policy::routes())
        .merge(ref_refresh::routes())
        .merge(specification::routes())
        .merge(proposals::routes())
        .merge(proposal_lifecycle::routes())
        .merge(delivery::routes())
        .merge(proposal_content::routes())
        .merge(drafts::routes())
        .merge(editor::routes())
        .merge(saves::routes())
        .merge(review_configuration::routes())
        .merge(reviews::routes())
        .merge(check_operations::routes())
        .merge(native_enforcement::routes())
        .merge(official_reviews::routes())
        .merge(review_readiness::routes())
        .merge(merge::routes())
        .merge(merge_history::routes())
        .merge(restoration_preview::routes())
        .merge(restoration_proposal::routes())
        .merge(ai_bundle_exports::routes())
        .merge(ai_imports::routes())
        .merge(product_questions::routes())
        .merge(review_visits::routes())
        .merge(unit_approvals::routes())
        .merge(discussions::routes())
        .merge(comparisons::routes())
        .route("/api/v1/health/live", get(live))
        .route("/api/v1/health/ready", get(ready))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

#[utoipa::path(get, path = "/api/v1/health/live", responses((status = 200, body = Health)))]
async fn live() -> Json<Health> {
    Json(Health { status: "live" })
}

/// Readiness currently covers the API's database dependency only.
/// Provider and storage readiness must be included when those adapters are wired.
#[utoipa::path(get, path = "/api/v1/health/ready", responses((status = 200, body = Health), (status = 503, body = Health)))]
async fn ready(State(state): State<AppState>) -> (StatusCode, Json<Health>) {
    let available = sqlx::query("SELECT 1")
        .execute(&state.database)
        .await
        .is_ok();
    if available {
        (StatusCode::OK, Json(Health { status: "ready" }))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(Health {
                status: "not_ready",
            }),
        )
    }
}

async fn not_found() -> (StatusCode, Json<ErrorBody>) {
    (
        StatusCode::NOT_FOUND,
        Json(ErrorBody {
            error: ApiError {
                code: "NOT_FOUND",
                message_he: "המשאב המבוקש לא נמצא.",
                trace_id: Uuid::new_v4(),
                retryable: false,
                field_errors: serde_json::json!({}),
                details: None,
            },
        }),
    )
}

async fn security_headers(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use sqlx::postgres::PgPoolOptions;
    use std::time::Duration;
    use tower::ServiceExt;

    fn app() -> Router {
        let database = PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(50))
            .connect_lazy("postgres://invalid:invalid@127.0.0.1:1/specspace")
            .unwrap();
        router(AppState::new(database))
    }

    #[tokio::test]
    async fn liveness_does_not_require_database() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health/live")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            response.headers()[header::X_CONTENT_TYPE_OPTIONS],
            "nosniff"
        );
    }

    #[tokio::test]
    async fn database_failure_prevents_readiness() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health/ready")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn unknown_resources_return_structured_errors() {
        let response = app()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/unrecognized")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["code"], "NOT_FOUND");
        assert!(Uuid::parse_str(value["error"]["trace_id"].as_str().unwrap()).is_ok());
    }
}
