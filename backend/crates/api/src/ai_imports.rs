use crate::{AppState, ErrorBody, auth, proposals};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use specspace_application::{
    ai_bundle::BundleManifest,
    ai_import::{self, CurrentDocument, ExportedDocument},
};
use specspace_infrastructure::{
    ai_bundles::{BundleExportError, PgAiBundles},
    ai_import_archive,
    bundle_storage::BundleObjectStore,
};
use std::{collections::HashMap, io::Read};
use uuid::Uuid;

const MAX_UPLOAD: usize = 50 * 1024 * 1024;

trait ImportRecoveryProvider: Send + Sync {
    async fn commit_receipt(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<specspace_git_adapter::CommitReceipt, specspace_git_adapter::GitError>;
    async fn commit_metadata(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<specspace_git_adapter::CommitMetadata, specspace_git_adapter::GitError>;
    async fn list_files(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<Vec<specspace_git_adapter::FileEntry>, specspace_git_adapter::GitError>;
}

impl<T: specspace_git_adapter::GitProvider + ?Sized> ImportRecoveryProvider for T {
    async fn commit_receipt(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<specspace_git_adapter::CommitReceipt, specspace_git_adapter::GitError> {
        specspace_git_adapter::GitProvider::commit_receipt(self, commit).await
    }
    async fn commit_metadata(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<specspace_git_adapter::CommitMetadata, specspace_git_adapter::GitError> {
        specspace_git_adapter::GitProvider::commit_metadata(self, commit).await
    }
    async fn list_files(
        &self,
        commit: &specspace_git_adapter::CommitSha,
    ) -> Result<Vec<specspace_git_adapter::FileEntry>, specspace_git_adapter::GitError> {
        specspace_git_adapter::GitProvider::list_files(self, commit).await
    }
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct FolderUpload {
    result_json: String,
    changes_json: String,
    files: HashMap<String, String>,
}
#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyRequest {
    expected_head_sha: String,
    preview_digest: String,
    action_ids: Vec<String>,
    delete_confirmations: Vec<String>,
    #[serde(default)]
    question_ids: Vec<String>,
}
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct Staged {
    import_session_id: Uuid,
    bundle_id: Uuid,
    result_sha256: String,
    state: String,
    replayed: bool,
    findings: Vec<ImportFinding>,
}
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct Preview {
    import_session_id: Uuid,
    bundle_id: Uuid,
    expected_head_sha: String,
    preview_digest: String,
    state: String,
    summary: String,
    actions: Vec<PreviewAction>,
    conflicts: Vec<ImportConflict>,
    findings: Vec<ImportFinding>,
    decisions_markdown: Option<String>,
    open_questions_json: Option<String>,
    imported_questions: Vec<ai_import::ImportedQuestion>,
}
#[derive(Deserialize, Serialize, utoipa::ToSchema)]
pub(crate) struct ImportFinding {
    code: String,
    path: String,
}
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct ImportConflict {
    path: String,
    base: Option<String>,
    current: Option<String>,
    proposed: Option<String>,
}
#[derive(Serialize, utoipa::ToSchema)]
pub(crate) struct PreviewAction {
    action_id: String,
    action: String,
    path: String,
    from_path: Option<String>,
    document_id: String,
    before: Option<String>,
    after: Option<String>,
    requires_delete_confirmation: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct ExpectedTreeEntry {
    path: String,
    blob_sha: String,
    size: u64,
    mode: String,
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/proposals/{proposal}/exports/{bundle}/imports",
            post(upload_zip).layer(DefaultBodyLimit::max(MAX_UPLOAD + 1024)),
        )
        .route(
            "/api/v1/proposals/{proposal}/exports/{bundle}/imports/files",
            post(upload_files).layer(DefaultBodyLimit::max(14 * 1024 * 1024)),
        )
        .route(
            "/api/v1/proposals/{proposal}/imports/{session}",
            get(preview),
        )
        .route(
            "/api/v1/proposals/{proposal}/imports/{session}/apply",
            post(apply),
        )
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports/{bundle}/imports",operation_id="stageAiBundleResultZip",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("bundle"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body(content=String,content_type="application/zip"),responses((status=202,body=Staged),(status=200,body=Staged),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=413,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn upload_zip(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
    body: Result<axum::body::Bytes, axum::extract::rejection::BytesRejection>,
) -> Response {
    let (actor, proposal, bundle) = match scope(&state, &headers, path).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let bytes = match body {
        Ok(b) => b,
        Err(e) => {
            return problem(
                if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    StatusCode::PAYLOAD_TOO_LARGE
                } else {
                    StatusCode::BAD_REQUEST
                },
                "INVALID_IMPORT_ARCHIVE",
            );
        }
    };
    let archive = match ai_import_archive::decode(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                match e {
                    ai_import_archive::ArchiveError::TooLarge => "IMPORT_TOO_LARGE",
                    _ => "INVALID_IMPORT_ARCHIVE",
                },
            );
        }
    };
    let result_sha256 = result_hash(&archive.result_json, &archive.changes_json, &archive.files);
    stage(
        &state,
        actor,
        proposal,
        bundle,
        None,
        archive.result_json,
        archive.changes_json,
        archive.files,
        result_sha256,
    )
    .await
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/exports/{bundle}/imports/files",operation_id="stageAiBundleResultFiles",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("bundle"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=FolderUpload,responses((status=202,body=Staged),(status=200,body=Staged),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=413,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn upload_files(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
    body: Result<Json<FolderUpload>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let (actor, proposal, bundle) = match scope(&state, &headers, path).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let body = match body {
        Ok(Json(v)) => v,
        Err(_) => return problem(StatusCode::BAD_REQUEST, "INVALID_IMPORT_MANIFEST"),
    };
    if body.files.len() > ai_import::MAX_RESULT_FILES {
        return problem(StatusCode::PAYLOAD_TOO_LARGE, "IMPORT_FILE_COUNT_LIMIT");
    }
    let (Ok(result), Ok(changes)) = (
        base64::engine::general_purpose::STANDARD.decode(body.result_json),
        base64::engine::general_purpose::STANDARD.decode(body.changes_json),
    ) else {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_MANIFEST");
    };
    let mut files = HashMap::new();
    let mut total = result.len() + changes.len();
    for (path, value) in body.files {
        if path.len() > 240 {
            return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_PATH");
        }
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(value) else {
            return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_FILE");
        };
        total = total.saturating_add(bytes.len());
        if total > ai_import::MAX_RESULT_BYTES {
            return problem(StatusCode::PAYLOAD_TOO_LARGE, "IMPORT_TOO_LARGE");
        }
        if files.insert(path, bytes).is_some() {
            return problem(StatusCode::UNPROCESSABLE_ENTITY, "DUPLICATE_IMPORT_FILE");
        }
    }
    let digest = result_hash(&result, &changes, &files);
    stage(
        &state, actor, proposal, bundle, None, result, changes, files, digest,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stage(
    state: &AppState,
    actor: Uuid,
    proposal: Uuid,
    bundle: Uuid,
    predecessor: Option<Uuid>,
    result: Vec<u8>,
    changes: Vec<u8>,
    files: HashMap<String, Vec<u8>>,
    upload_hash: String,
) -> Response {
    let journal = PgAiBundles::new(state.database.clone());
    let record = match journal.import_bundle(actor, proposal, bundle).await {
        Ok(Some(r)) => r,
        Ok(None) => return problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
    };
    let manifest: BundleManifest = match serde_json::from_value(record.manifest.clone()) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "INVALID_BUNDLE_MANIFEST"),
    };
    if manifest.validate().is_err()
        || manifest.bundle_id != bundle
        || manifest.proposal_id != proposal
        || manifest.repository_id != record.repository_id
    {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "BUNDLE_IDENTITY_MISMATCH");
    }
    let storage = match state.bundle_objects.as_ref() {
        Some(s) => s,
        None => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_STORAGE_UNAVAILABLE",
            );
        }
    };
    let export_bytes = match storage.get(&record.storage_key, MAX_UPLOAD).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::NOT_FOUND, "BUNDLE_NOT_FOUND"),
    };
    let provider = match state.books.provider_for_worker(record.repository_id).await {
        Ok(v) => v,
        Err(_) => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_PROVIDER_UNAVAILABLE",
            );
        }
    };
    let (head, exported, current, exported_catalog) = match read_snapshot(
        provider.as_ref(),
        &specspace_infrastructure::ai_bundles::ImportSessionRecord {
            id: Uuid::nil(),
            organization_id: record.organization_id,
            proposal_id: proposal,
            bundle_id: bundle,
            actor_id: actor,
            result_sha256: String::new(),
            object_key: String::new(),
            export_head_sha: record.export_head_sha.clone(),
            state: String::new(),
            preview_digest: None,
            expires_at: String::new(),
            findings: serde_json::json!([]),
            branch: record.branch.clone(),
            repository_id: record.repository_id,
        },
        &manifest,
        &export_bytes,
    )
    .await
    {
        Ok(v) => v,
        Err(code) => return problem(StatusCode::CONFLICT, code),
    };
    let preliminary = ai_import::plan(
        &manifest,
        &result,
        &changes,
        &files,
        &current,
        &exported,
        &exported_catalog,
    );
    let findings = match preliminary {
        Ok(_) => vec![],
        Err(ai_import::ImportError::Conflict(path)) => {
            vec![ImportFinding {
                code: "IMPORT_CONFLICT".into(),
                path,
            }]
        }
        Err(ai_import::ImportError::MissingFile(path)) => {
            vec![ImportFinding {
                code: "IMPORT_FILE_MISSING".into(),
                path,
            }]
        }
        Err(e) => return import_error(e),
    };
    let _ = head;
    let mut result_files = files.clone();
    let session = Uuid::new_v4();
    let key = format!(
        "specspace/imports/{}/{}/{}.zip",
        record.organization_id, bundle, session
    );
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    use std::io::Write;
    for (name, bytes) in [
        ("result.json", result.as_slice()),
        ("changes.json", changes.as_slice()),
    ] {
        if zip
            .start_file(name, zip::write::SimpleFileOptions::default())
            .is_err()
            || zip.write_all(bytes).is_err()
        {
            return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_STAGE_FAILED");
        }
    }
    for (name, bytes) in result_files.drain() {
        if zip
            .start_file(name, zip::write::SimpleFileOptions::default())
            .is_err()
            || zip.write_all(&bytes).is_err()
        {
            return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_STAGE_FAILED");
        }
    }
    let bytes = match zip.finish() {
        Ok(v) => v.into_inner(),
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_STAGE_FAILED"),
    };
    if storage.put(&key, bytes).await.is_err() {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "IMPORT_STORAGE_UNAVAILABLE",
        );
    }
    let (staged, replayed) = match journal
        .stage_import(
            actor,
            proposal,
            bundle,
            predecessor,
            &upload_hash,
            &key,
            &record.export_head_sha,
            serde_json::json!(findings),
        )
        .await
    {
        Ok(value) => value,
        Err(e) => return bundle_error(e),
    };
    if replayed && let Err(error) = storage.delete(&key).await {
        tracing::error!(?error, "failed to delete duplicate AI import replay object");
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            "IMPORT_STORAGE_CLEANUP_FAILED",
        );
    }
    (
        if replayed {
            StatusCode::OK
        } else {
            StatusCode::ACCEPTED
        },
        Json(Staged {
            import_session_id: staged,
            bundle_id: bundle,
            result_sha256: upload_hash,
            state: if replayed { "APPLIED" } else { "READY" }.into(),
            replayed,
            findings,
        }),
    )
        .into_response()
}

#[utoipa::path(get,path="/api/v1/proposals/{proposal}/imports/{session}",operation_id="previewAiBundleImport",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("session"=Uuid,Path),("X-Expected-Actor"=Uuid,Header)),responses((status=200,body=Preview),(status=401,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
) -> Response {
    let (actor, proposal, session) = match session_scope(&state, &headers, path).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let journal = PgAiBundles::new(state.database.clone());
    let Some(record) = (match journal.import_session(actor, proposal, session).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
    }) else {
        return problem(StatusCode::NOT_FOUND, "NOT_FOUND");
    };
    let storage = match state.bundle_objects.as_ref() {
        Some(s) => s,
        None => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_STORAGE_UNAVAILABLE",
            );
        }
    };
    let bytes = match storage.get(&record.object_key, MAX_UPLOAD).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::NOT_FOUND, "IMPORT_NOT_FOUND"),
    };
    let archive = match ai_import_archive::decode(&bytes) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_ARCHIVE"),
    };
    let manifest: BundleManifest = match sqlx::query_scalar(
        "SELECT manifest FROM export_bundles WHERE id=$1 AND status='READY'",
    )
    .bind(record.bundle_id)
    .fetch_one(&state.database)
    .await
    {
        Ok(v) => match serde_json::from_value(v) {
            Ok(v) => v,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "INVALID_BUNDLE_MANIFEST"),
        },
        Err(_) => return problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
    };
    let repository = record.repository_id;
    let provider = match state.books.provider_for_worker(repository).await {
        Ok(v) => v,
        Err(_) => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_PROVIDER_UNAVAILABLE",
            );
        }
    };
    let export_key:Option<String>=match sqlx::query_scalar("SELECT storage_key FROM export_bundles WHERE id=$1 AND status='READY' AND expires_at>clock_timestamp()").bind(record.bundle_id).fetch_optional(&state.database).await{Ok(v)=>v,Err(_)=>return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_UNAVAILABLE")};
    let Some(export_key) = export_key else {
        return problem(StatusCode::NOT_FOUND, "NOT_FOUND");
    };
    let original_bundle = match storage.get(&export_key, 50 * 1024 * 1024).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::NOT_FOUND, "BUNDLE_NOT_FOUND"),
    };
    let (head, exported, current, exported_catalog) =
        match read_snapshot(provider.as_ref(), &record, &manifest, &original_bundle).await {
            Ok(v) => v,
            Err(code) => return problem(StatusCode::CONFLICT, code),
        };
    let plan = match ai_import::plan(
        &manifest,
        &archive.result_json,
        &archive.changes_json,
        &archive.files,
        &current,
        &exported,
        &exported_catalog,
    ) {
        Ok(v) => v,
        Err(ai_import::ImportError::Conflict(path)) => {
            let conflicts = conflict_details(
                &archive.changes_json,
                &archive.files,
                &path,
                &current,
                &exported,
            );
            let findings = record
                .findings
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|finding| serde_json::from_value(finding.clone()).ok())
                .collect();
            return Json(Preview {
                import_session_id: session,
                bundle_id: record.bundle_id,
                expected_head_sha: head,
                preview_digest: String::new(),
                state: "CONFLICT".into(),
                summary: "The proposal branch changed in a conflicting region. Review base, current, and proposed text before preparing a corrected result.".into(),
                actions: vec![],
                conflicts,
                findings,
                decisions_markdown: None,
                open_questions_json: None,
                imported_questions: vec![],
            })
            .into_response();
        }
        Err(ai_import::ImportError::MissingFile(path)) => {
            let findings = vec![ImportFinding {
                code: "IMPORT_FILE_MISSING".into(),
                path,
            }];
            return Json(Preview {
                import_session_id: session,
                bundle_id: record.bundle_id,
                expected_head_sha: head,
                preview_digest: String::new(),
                state: "NEEDS_REPAIR".into(),
                summary: "התוצאה נשמרה באזור בדיקה, אך חסרים קבצים שהוצהרו. תקנו את התוצאה והעלו קובץ מתוקן.".into(),
                actions: vec![],
                conflicts: vec![],
                findings,
                decisions_markdown: None,
                open_questions_json: None,
                imported_questions: vec![],
            })
            .into_response();
        }
        Err(e) => return import_error(e),
    };
    let actions = render_actions(&plan, &current);
    let digest = plan_digest(&plan, &head);
    if journal
        .set_preview(session, actor, &digest, serde_json::json!([]))
        .await
        .is_err()
    {
        return problem(StatusCode::CONFLICT, "IMPORT_SESSION_STALE");
    }
    Json(Preview {
        import_session_id: session,
        bundle_id: record.bundle_id,
        expected_head_sha: head,
        preview_digest: digest,
        state: record.state,
        summary: plan.summary,
        actions,
        conflicts: vec![],
        findings: vec![],
        decisions_markdown: plan.decisions_markdown,
        open_questions_json: plan.open_questions_json,
        imported_questions: plan.imported_questions,
    })
    .into_response()
}

#[utoipa::path(post,path="/api/v1/proposals/{proposal}/imports/{session}/apply",operation_id="applyAiBundleImport",security(("sessionCookie"=[])),params(("proposal"=Uuid,Path),("session"=Uuid,Path),("X-Expected-Actor"=Uuid,Header),("Origin"=String,Header),("X-XSRF-TOKEN"=String,Header)),request_body=ApplyRequest,responses((status=200,description="One expected-head commit applied to the proposal branch"),(status=400,body=ErrorBody),(status=401,body=ErrorBody),(status=403,body=ErrorBody),(status=404,body=ErrorBody),(status=409,body=ErrorBody),(status=422,body=ErrorBody),(status=503,body=ErrorBody)))]
pub(crate) async fn apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
    body: Result<Json<ApplyRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let actor = match auth::authenticate(&state, &headers).await {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if let Err(e) = auth::verify_actor(&headers, &actor) {
        return e.into_response();
    }
    if let Err(e) = auth::verify_write(&state, &headers, &actor) {
        return e.into_response();
    }
    let Ok(Path((proposal, session))) = path else {
        return proposals::invalid_query();
    };
    let request = match body {
        Ok(Json(v)) => v,
        Err(_) => return problem(StatusCode::BAD_REQUEST, "INVALID_IMPORT_APPLY"),
    };
    if request.action_ids.is_empty()
        || request.action_ids.len() > 50
        || request.question_ids.len() > 50
        || request
            .action_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != request.action_ids.len()
        || request
            .question_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            != request.question_ids.len()
    {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_SELECTION");
    }
    let journal = PgAiBundles::new(state.database.clone());
    let record = match journal
        .import_session(actor.user_id, proposal, session)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
    };
    if record.state == "APPLIED" {
        return problem(StatusCode::CONFLICT, "IMPORT_ALREADY_APPLIED");
    }
    let storage = match state.bundle_objects.as_ref() {
        Some(s) => s,
        None => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_STORAGE_UNAVAILABLE",
            );
        }
    };
    let result_bytes = match storage.get(&record.object_key, MAX_UPLOAD).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::NOT_FOUND, "IMPORT_NOT_FOUND"),
    };
    let archived = match ai_import_archive::decode(&result_bytes) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_ARCHIVE"),
    };
    let (manifest, export_bytes) =
        match load_bundle(&state, record.bundle_id, storage.as_ref()).await {
            Ok(v) => v,
            Err(r) => return r,
        };
    let provider = match state.books.provider_for_worker(record.repository_id).await {
        Ok(v) => v,
        Err(_) => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_PROVIDER_UNAVAILABLE",
            );
        }
    };
    let recovery: Option<(String, String, i64, String, serde_json::Value, String, serde_json::Value)> =
        match sqlx::query_as("SELECT o.state,i.expected_head_sha,i.expected_version,i.preview_digest,i.expected_tree,i.branch,i.selected_questions FROM git_operations o JOIN ai_import_apply_intents i ON i.session_id=o.id WHERE o.id=$1 AND o.organization_id=$2 AND o.proposal_id=$3 AND o.actor_id=$4 AND o.kind='IMPORT_APPLY'")
            .bind(record.id).bind(record.organization_id).bind(proposal).bind(actor.user_id)
            .fetch_optional(&state.database).await {
            Ok(v) => v,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
        };
    if let Some((
        operation_state,
        expected_head,
        expected_version,
        intent_digest,
        tree_json,
        intent_branch,
        selected_questions_json,
    )) = recovery
    {
        if !matches!(operation_state.as_str(), "RUNNING" | "UNKNOWN") {
            return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED");
        }
        let expected = match specspace_git_adapter::CommitSha::parse(&expected_head) {
            Ok(v) => v,
            Err(_) => return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED"),
        };
        let branch = match specspace_domain::BranchName::parse(&intent_branch) {
            Ok(v) if intent_branch == record.branch => v,
            _ => return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED"),
        };
        let expected_tree: Vec<ExpectedTreeEntry> =
            match serde_json::from_value::<Vec<ExpectedTreeEntry>>(tree_json) {
                Ok(v) if !v.is_empty() && v.len() <= 50_000 => v,
                _ => return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED"),
            };
        let selected_questions: Vec<ai_import::ImportedQuestion> =
            match serde_json::from_value::<Vec<ai_import::ImportedQuestion>>(
                selected_questions_json,
            ) {
                Ok(v) if v.len() <= 50 => v,
                _ => return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED"),
            };
        let observed = match provider.branch_head(&branch).await {
            Ok(v) => v,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_RESULT_UNKNOWN"),
        };
        let imported_commit = if observed == expected {
            None
        } else {
            find_recovered_import_commit(
                provider.as_ref(),
                record.id,
                actor.user_id,
                &expected,
                &observed,
                &expected_tree,
            )
            .await
        };
        let Some(imported_commit) = imported_commit else {
            return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED");
        };
        if provider.branch_head(&branch).await.ok().as_ref() != Some(&observed) {
            return problem(StatusCode::CONFLICT, "IMPORT_RECONCILIATION_REQUIRED");
        }
        if let Err(code) = finalize_import_database(
            &state,
            &record,
            actor.user_id,
            &intent_branch,
            &expected_head,
            expected_version,
            &intent_digest,
            imported_commit.as_str(),
            observed.as_str(),
            &selected_questions,
        )
        .await
        {
            return problem(StatusCode::SERVICE_UNAVAILABLE, code);
        }
        return Json(serde_json::json!({"import_session_id":record.id,"proposal_id":proposal,"head_sha":observed.as_str(),"state":"APPLIED","requires_product_review":true,"reconciled":true})).into_response();
    }
    let (head, exported, current, exported_catalog) =
        match read_snapshot(provider.as_ref(), &record, &manifest, &export_bytes).await {
            Ok(v) => v,
            Err(code) => return problem(StatusCode::CONFLICT, code),
        };
    if head != request.expected_head_sha {
        return problem(StatusCode::CONFLICT, "IMPORT_HEAD_CHANGED");
    }
    let plan = match ai_import::plan(
        &manifest,
        &archived.result_json,
        &archived.changes_json,
        &archived.files,
        &current,
        &exported,
        &exported_catalog,
    ) {
        Ok(v) => v,
        Err(e) => return import_error(e),
    };
    if request
        .question_ids
        .iter()
        .any(|id| !plan.imported_questions.iter().any(|q| q.id == *id))
    {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INVALID_IMPORT_QUESTION_SELECTION",
        );
    }
    let selected_questions: Vec<_> = plan
        .imported_questions
        .iter()
        .filter(|question| request.question_ids.contains(&question.id))
        .cloned()
        .collect();
    let digest = plan_digest(&plan, &head);
    if digest != request.preview_digest || record.preview_digest.as_deref() != Some(&digest) {
        return problem(StatusCode::CONFLICT, "IMPORT_PREVIEW_STALE");
    }
    let rows = render_actions(&plan, &current);
    let available: std::collections::HashMap<_, _> =
        rows.iter().map(|r| (r.action_id.as_str(), r)).collect();
    if request
        .action_ids
        .iter()
        .any(|id| !available.contains_key(id.as_str()))
    {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_SELECTION");
    }
    let mut deletes: Vec<_> = request
        .action_ids
        .iter()
        .filter_map(|id| {
            available
                .get(id.as_str())
                .filter(|row| row.requires_delete_confirmation)
                .map(|row| row.document_id.clone())
        })
        .collect();
    deletes.sort();
    let mut confirmations = request.delete_confirmations.clone();
    confirmations.sort();
    if deletes != confirmations {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "DELETE_CONFIRMATION_REQUIRED",
        );
    }
    let mut tx = match state.database.begin().await {
        Ok(tx) => tx,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
    };
    let proposal_row: Option<(Uuid,String,String,i64)> = match sqlx::query_as("SELECT p.organization_id,p.branch,p.head_sha,p.version FROM proposals p JOIN organizations o ON o.id=p.organization_id JOIN export_bundles b ON b.id=$4 AND b.organization_id=p.organization_id AND b.proposal_id=p.id WHERE p.id=$1 AND p.repository_id=$2 AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND b.status='READY' AND b.expires_at>clock_timestamp() AND o.external_ai_export_enabled AND o.policy_version=b.policy_version AND EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=p.organization_id AND m.user_id=$3 AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE') AND (p.owner_id=$3 OR p.author_id=$3 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$3 AND c.access='EDIT')) FOR UPDATE OF p,o").bind(proposal).bind(record.repository_id).bind(actor.user_id).bind(record.bundle_id).fetch_optional(&mut *tx).await { Ok(v)=>v, Err(_)=>return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_UNAVAILABLE") };
    let Some((organization, branch_text, db_head, version)) = proposal_row else {
        return problem(StatusCode::NOT_FOUND, "NOT_FOUND");
    };
    if db_head != head {
        return problem(StatusCode::CONFLICT, "IMPORT_HEAD_CHANGED");
    }
    for suggestion in selected_questions
        .iter()
        .filter(|question| question.kind == "DECISION")
    {
        let original_id = suggestion
            .id
            .strip_prefix("decision:")
            .and_then(|value| Uuid::parse_str(value).ok());
        let Some(original_id) = original_id else {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_IMPORT_QUESTION_SELECTION",
            );
        };
        let source_text: Option<String> = match sqlx::query_scalar(
            "SELECT r.question_text FROM product_questions q JOIN LATERAL (SELECT question_text FROM product_question_revisions WHERE organization_id=q.organization_id AND proposal_id=q.proposal_id AND question_id=q.id ORDER BY version DESC LIMIT 1) r ON true WHERE q.organization_id=$1 AND q.proposal_id=$2 AND q.id=$3",
        )
        .bind(organization)
        .bind(proposal)
        .bind(original_id)
        .fetch_optional(&mut *tx)
        .await
        {
            Ok(value) => value,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
        };
        if source_text.as_deref() != Some(suggestion.text.as_str()) {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_IMPORT_QUESTION_SELECTION",
            );
        }
    }
    let busy:bool=match sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM git_operations WHERE proposal_id=$1 AND kind IN ('COMMIT','SUBMIT','IMPORT_APPLY','REFRESH_BASE','MERGE','REVERT') AND state IN ('PENDING','RUNNING','UNKNOWN'))").bind(proposal).fetch_one(&mut *tx).await{Ok(v)=>v,Err(_)=>return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_UNAVAILABLE")};
    if busy {
        return problem(StatusCode::CONFLICT, "GIT_OPERATION_PENDING");
    }
    let expected_head = match specspace_git_adapter::CommitSha::parse(&head) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::CONFLICT, "IMPORT_HEAD_INVALID"),
    };
    let catalog_path = match specspace_domain::RepositoryPath::parse(".specspace/catalog.json") {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_CATALOG_INVALID"),
    };
    let mut catalog: specspace_document_engine::catalog::Catalog =
        match provider.read_text(&expected_head, &catalog_path).await {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(v) => v,
                Err(_) => return problem(StatusCode::CONFLICT, "IMPORT_CATALOG_INVALID"),
            },
            Err(_) => return problem(StatusCode::CONFLICT, "IMPORT_CATALOG_INVALID"),
        };
    let original_catalog_order: Vec<String> = catalog
        .documents
        .iter()
        .map(|entry| entry.document_id.clone())
        .collect();
    let mut docs: std::collections::HashMap<String, (String, String)> = current
        .iter()
        .map(|d| (d.document_id.clone(), (d.path.clone(), d.markdown.clone())))
        .collect();
    use ai_import::PlannedAction::*;
    for (index, action) in plan.actions.iter().enumerate() {
        if !request.action_ids.iter().any(|id| id == &index.to_string()) {
            continue;
        }
        match action {
            Create {
                path,
                document_id,
                markdown,
            } => {
                docs.insert(document_id.clone(), (path.clone(), markdown.clone()));
            }
            Update {
                path,
                document_id,
                markdown,
            } => {
                docs.insert(document_id.clone(), (path.clone(), markdown.clone()));
            }
            Delete { document_id, .. } => {
                docs.remove(document_id);
            }
            ReorderCatalog { .. } => {}
            Rename {
                path,
                document_id,
                markdown,
                ..
            } => {
                docs.insert(document_id.clone(), (path.clone(), markdown.clone()));
            }
        }
    }
    catalog.documents = match catalog_after_import(
        &original_catalog_order,
        &plan.actions,
        &request.action_ids,
        &docs,
    ) {
        Some(entries) => entries,
        None => return problem(StatusCode::CONFLICT, "IMPORT_CATALOG_INVALID"),
    };
    let mut sources = Vec::new();
    for entry in &catalog.documents {
        let Some((_, text)) = docs.get(&entry.document_id) else {
            return problem(StatusCode::CONFLICT, "IMPORT_CATALOG_INVALID");
        };
        sources.push((entry.path.clone(), text.clone()));
    }
    let tree = match provider.list_files(&expected_head).await {
        Ok(v) => v,
        Err(_) => {
            return problem(
                StatusCode::SERVICE_UNAVAILABLE,
                "IMPORT_PROVIDER_UNAVAILABLE",
            );
        }
    };
    let asset_paths: std::collections::HashSet<String> = tree
        .iter()
        .map(|e| e.path.as_str().to_owned())
        .filter(|p| specspace_document_engine::media::valid_path(p))
        .collect();
    let mut parsed = Vec::new();
    for (path, text) in &sources {
        let document = match specspace_document_engine::markdown::parse(text) {
            Ok(v) => v,
            Err(_) => return problem(StatusCode::UNPROCESSABLE_ENTITY, "IMPORT_MARKDOWN_INVALID"),
        };
        parsed.push((path.as_str(), document));
    }
    if specspace_document_engine::catalog::validate(&catalog, &parsed).is_err() {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, "IMPORT_CATALOG_INVALID");
    }
    let validation = specspace_document_engine::save_validation::validate(
        &catalog,
        &docs
            .iter()
            .map(|(id, (path, text))| {
                let _ = id;
                (path.clone(), text.clone())
            })
            .collect::<Vec<_>>(),
        &asset_paths,
    );
    if !validation.ready() {
        return proposals::problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "IMPORT_VALIDATION_FAILED",
            "נמצאו חסמים באחת מפעולות הייבוא שנבחרו.",
            false,
            Some(serde_json::json!({
                "findings": validation.findings,
                "findings_total": validation.findings_total,
                "blockers_total": validation.blockers_total,
                "findings_truncated": validation.findings_truncated,
            })),
        );
    }
    let branch = match specspace_domain::BranchName::parse(&branch_text) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::CONFLICT, "INVALID_IMPORT_BRANCH"),
    };
    let expected = match specspace_git_adapter::CommitSha::parse(&head) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::CONFLICT, "INVALID_IMPORT_HEAD"),
    };
    let operation = session;
    let idempotency = format!("ai-import:{session}");
    if sqlx::query("INSERT INTO git_operations(id,organization_id,proposal_id,actor_id,kind,idempotency_key,request_hash,expected_sha,state) VALUES($1,$2,$3,$4,'IMPORT_APPLY',$5,$6,$7,'RUNNING')").bind(operation).bind(organization).bind(proposal).bind(actor.user_id).bind(idempotency).bind(&digest).bind(&head).execute(&mut *tx).await.is_err(){return problem(StatusCode::CONFLICT,"IMPORT_ALREADY_APPLYING")}
    let mut file_changes = Vec::new();
    for (index, action) in plan.actions.iter().enumerate() {
        if !request.action_ids.contains(&index.to_string()) {
            continue;
        }
        match action {
            Create {
                path,
                document_id,
                markdown,
            }
            | Update {
                path,
                document_id,
                markdown,
            } => {
                let path = match specspace_domain::RepositoryPath::parse(path.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_PATH");
                    }
                };
                let _ = document_id;
                file_changes.push(specspace_git_adapter::FileChange::Put {
                    path,
                    content: markdown.as_bytes().to_vec(),
                });
            }
            Delete { path, .. } => {
                let path = match specspace_domain::RepositoryPath::parse(path.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_PATH");
                    }
                };
                file_changes.push(specspace_git_adapter::FileChange::Delete { path })
            }
            Rename {
                from_path,
                path,
                markdown,
                ..
            } => {
                let from_path = match specspace_domain::RepositoryPath::parse(from_path.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_PATH");
                    }
                };
                let path = match specspace_domain::RepositoryPath::parse(path.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        return problem(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_IMPORT_PATH");
                    }
                };
                file_changes.push(specspace_git_adapter::FileChange::Delete { path: from_path });
                file_changes.push(specspace_git_adapter::FileChange::Put {
                    path,
                    content: markdown.as_bytes().to_vec(),
                });
            }
            ReorderCatalog { .. } => {}
        }
    }
    let catalog_content = match serde_json::to_vec_pretty(&catalog) {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_CATALOG_INVALID"),
    };
    let catalog_path = match specspace_domain::RepositoryPath::parse(".specspace/catalog.json") {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_CATALOG_INVALID"),
    };
    file_changes.push(specspace_git_adapter::FileChange::Put {
        path: catalog_path,
        content: catalog_content,
    });
    let expected_tree = match expected_import_tree(&tree, &file_changes, head.len()) {
        Ok(value) => value,
        Err(code) => return problem(StatusCode::CONFLICT, code),
    };
    let selected_questions_json = match serde_json::to_value(&selected_questions) {
        Ok(value) => value,
        Err(_) => {
            return problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INVALID_IMPORT_QUESTIONS",
            );
        }
    };
    if sqlx::query("INSERT INTO ai_import_apply_intents(session_id,organization_id,proposal_id,actor_id,branch,expected_head_sha,expected_version,preview_digest,expected_tree,selected_questions) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
        .bind(session).bind(organization).bind(proposal).bind(actor.user_id).bind(&branch_text)
        .bind(&head).bind(version).bind(&digest).bind(expected_tree).bind(selected_questions_json).execute(&mut *tx).await.is_err() {
        return problem(StatusCode::CONFLICT, "IMPORT_ALREADY_APPLYING");
    }
    if tx.commit().await.is_err() {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE");
    }
    let message = format!(
        "Import reviewed AI result\n\nSpecSpace-Operation: {operation}\nSpecSpace-Actor: {}",
        actor.user_id
    );
    let commit = match provider
        .commit(specspace_git_adapter::CommitRequest {
            operation_id: operation,
            branch: &branch,
            expected_head: &expected,
            message: &message,
            actor_id: actor.user_id,
            changes: &file_changes,
        })
        .await
    {
        Ok(c) => c,
        Err(_) => {
            // A timeout may happen after the provider has written the commit.
            // Reconcile the branch tip before reporting an uncertain result;
            // never issue the same write a second time from this request.
            let observed = provider.branch_head(&branch).await.ok();
            let reconciled = if let Some(observed) = observed {
                if provider
                    .commit_receipt(&observed)
                    .await
                    .is_ok_and(|receipt| {
                        receipt.matches_operation(operation, actor.user_id, &expected)
                    })
                    && verify_import_tree(
                        provider.as_ref(),
                        &branch,
                        operation,
                        actor.user_id,
                        &expected,
                        &observed,
                        &tree,
                        &file_changes,
                    )
                    .await
                {
                    Some(observed)
                } else {
                    None
                }
            } else {
                None
            };
            match reconciled {
                Some(commit) => commit,
                None => {
                    let _=sqlx::query("UPDATE git_operations SET state='UNKNOWN',error_code='IMPORT_RESULT_UNKNOWN',updated_at=clock_timestamp() WHERE id=$1").bind(operation).execute(&state.database).await;
                    return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_RESULT_UNKNOWN");
                }
            }
        }
    };
    let receipt = match provider.commit_receipt(&commit).await {
        Ok(v) => v,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_VERIFY_FAILED"),
    };
    if !receipt.matches_operation(operation, actor.user_id, &expected) {
        return problem(StatusCode::CONFLICT, "IMPORT_VERIFY_FAILED");
    }
    if !verify_import_tree(
        provider.as_ref(),
        &branch,
        operation,
        actor.user_id,
        &expected,
        &commit,
        &tree,
        &file_changes,
    )
    .await
    {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_VERIFY_FAILED");
    }
    let mut tx = match state.database.begin().await {
        Ok(tx) => tx,
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_FINALIZE_PENDING"),
    };
    let updated:Option<i64>=match sqlx::query_scalar("UPDATE proposals SET head_sha=$3,version=version+1,state='DRAFT',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND head_sha=$4 AND version=$5 RETURNING version").bind(proposal).bind(organization).bind(commit.as_str()).bind(&head).bind(version).fetch_optional(&mut *tx).await{Ok(v)=>v,Err(_)=>return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_FINALIZE_PENDING")};
    let Some(updated_version) = updated else {
        return problem(StatusCode::CONFLICT, "IMPORT_FINALIZE_PENDING");
    };
    if sqlx::query("UPDATE git_operations SET state='SUCCEEDED',result_sha=$2,updated_at=clock_timestamp() WHERE id=$1 AND state IN ('RUNNING','UNKNOWN')").bind(operation).bind(commit.as_str()).execute(&mut *tx).await.map(|r|r.rows_affected()!=1).unwrap_or(true){return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_FINALIZE_PENDING")};
    if sqlx::query("UPDATE ai_import_sessions SET state='APPLIED',applied_head_sha=$2 WHERE id=$1 AND actor_id=$3 AND state='READY' AND preview_digest=$4").bind(session).bind(commit.as_str()).bind(actor.user_id).bind(&digest).execute(&mut *tx).await.map(|r|r.rows_affected()!=1).unwrap_or(true){return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_FINALIZE_PENDING")};
    if specspace_infrastructure::product_questions::PgProductQuestions::import_selected_in_transaction(
        &mut tx, actor.user_id, proposal, session, &selected_questions,
    ).await.is_err() {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_FINALIZE_PENDING");
    }
    if sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'AI_IMPORT_APPLIED',$4,$5,$6,$7,'VERIFIED')").bind(Uuid::new_v4()).bind(organization).bind(actor.user_id).bind(proposal).bind(&head).bind(commit.as_str()).bind(operation).execute(&mut *tx).await.is_err(){return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_FINALIZE_PENDING")};
    if sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_CONTENT_CHANGED',$3,$4)").bind(Uuid::new_v4()).bind(organization).bind(proposal).bind(serde_json::json!({"operation_id":operation,"before_head_sha":head,"head_sha":commit.as_str(),"proposal_version":updated_version,"invalidate_review":true})).execute(&mut *tx).await.is_err(){return problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_FINALIZE_PENDING")};
    if tx.commit().await.is_err() {
        return problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_FINALIZE_PENDING");
    }
    Json(serde_json::json!({"import_session_id":session,"proposal_id":proposal,"head_sha":commit.as_str(),"state":"APPLIED","requires_product_review":true})).into_response()
}

#[allow(clippy::too_many_arguments)]
async fn verify_import_tree(
    provider: &dyn specspace_git_adapter::GitProvider,
    branch: &specspace_domain::BranchName,
    operation: Uuid,
    actor: Uuid,
    expected: &specspace_git_adapter::CommitSha,
    commit: &specspace_git_adapter::CommitSha,
    before: &[specspace_git_adapter::FileEntry],
    changes: &[specspace_git_adapter::FileChange],
) -> bool {
    use specspace_git_adapter::{FileChange, FileMode};
    if provider.branch_head(branch).await.ok().as_ref() != Some(commit) {
        return false;
    }
    let Ok(after) = provider.list_files(commit).await else {
        return false;
    };
    let old: HashMap<_, _> = before
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let actual: HashMap<_, _> = after
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    if actual.len() != after.len() {
        return false;
    }
    let mut touched = std::collections::HashSet::new();
    for change in changes {
        let path = match change {
            FileChange::Put { path, .. } | FileChange::Delete { path } => path.as_str(),
        };
        if !touched.insert(path) {
            return false;
        };
    }
    for (path, entry) in &old {
        if !touched.contains(path)
            && actual.get(path).is_none_or(|current| {
                current.blob_sha != entry.blob_sha
                    || current.size != entry.size
                    || current.mode != entry.mode
            })
        {
            return false;
        }
    }
    for change in changes {
        match change {
            FileChange::Delete { path } => {
                if actual.contains_key(path.as_str()) {
                    return false;
                }
            }
            FileChange::Put { path, content } => {
                let Some(entry) = actual.get(path.as_str()) else {
                    return false;
                };
                if entry.mode != FileMode::Regular || entry.size != content.len() as u64 {
                    return false;
                }
                let Ok(bytes) = provider
                    .read_bytes(commit, path, content.len().saturating_add(1))
                    .await
                else {
                    return false;
                };
                if bytes != *content
                    || git_blob_hash(&bytes, entry.blob_sha.as_str().len())
                        != entry.blob_sha.as_str()
                {
                    return false;
                }
            }
        }
    }
    provider
        .commit_receipt(commit)
        .await
        .is_ok_and(|receipt| receipt.matches_operation(operation, actor, expected))
}

async fn read_snapshot(
    provider: &dyn specspace_git_adapter::GitProvider,
    record: &specspace_infrastructure::ai_bundles::ImportSessionRecord,
    manifest: &BundleManifest,
    original_bundle: &[u8],
) -> Result<
    (
        String,
        Vec<ExportedDocument>,
        Vec<CurrentDocument>,
        HashMap<String, String>,
    ),
    &'static str,
> {
    use specspace_domain::{BranchName, RepositoryPath};
    use specspace_git_adapter::FileMode;
    let branch = BranchName::parse(&record.branch).map_err(|_| "INVALID_IMPORT_BRANCH")?;
    let head = provider
        .branch_head(&branch)
        .await
        .map_err(|_| "IMPORT_PROVIDER_UNAVAILABLE")?;
    let export_head = specspace_git_adapter::CommitSha::parse(&record.export_head_sha)
        .map_err(|_| "INVALID_EXPORT_HEAD")?;
    if !provider
        .is_ancestor(&export_head, &head)
        .await
        .map_err(|_| "IMPORT_PROVIDER_UNAVAILABLE")?
    {
        return Err("IMPORT_BRANCH_REPLACED");
    }
    let entries = provider
        .list_files(&head)
        .await
        .map_err(|_| "IMPORT_PROVIDER_UNAVAILABLE")?;
    let mut tree = HashMap::new();
    for entry in entries {
        if tree.insert(entry.path.as_str().to_owned(), entry).is_some() {
            return Err("INVALID_IMPORT_TREE");
        }
    }
    let catalog_path =
        RepositoryPath::parse(".specspace/catalog.json").map_err(|_| "INVALID_IMPORT_CATALOG")?;
    let catalog_file = tree
        .get(catalog_path.as_str())
        .ok_or("INVALID_IMPORT_CATALOG")?;
    if catalog_file.mode != FileMode::Regular || catalog_file.size > 2 * 1024 * 1024 {
        return Err("INVALID_IMPORT_CATALOG");
    }
    let catalog_text = provider
        .read_text(&head, &catalog_path)
        .await
        .map_err(|_| "IMPORT_PROVIDER_UNAVAILABLE")?;
    if catalog_text.len() as u64 != catalog_file.size
        || git_blob_hash(
            catalog_text.as_bytes(),
            catalog_file.blob_sha.as_str().len(),
        ) != catalog_file.blob_sha.as_str()
    {
        return Err("INVALID_IMPORT_CATALOG");
    }
    let catalog: specspace_document_engine::catalog::Catalog =
        serde_json::from_str(&catalog_text).map_err(|_| "INVALID_IMPORT_CATALOG")?;
    if catalog.schema_version != 1 || catalog.documents.len() > 1000 {
        return Err("INVALID_IMPORT_CATALOG");
    }
    let catalog_paths: std::collections::HashSet<_> = catalog
        .documents
        .iter()
        .map(|doc| doc.path.to_lowercase())
        .collect();
    for path in tree
        .keys()
        .filter(|path| path.starts_with("docs/") && path.ends_with(".md"))
    {
        if !catalog_paths.contains(&path.to_lowercase()) {
            return Err("IMPORT_CATALOG_HAS_ORPHANS");
        }
    }
    if catalog_paths.len() > 1000 {
        return Err("IMPORT_BOOK_TOO_LARGE");
    }
    let mut current = Vec::new();
    let mut text_bytes = 0u64;
    for doc in catalog.documents {
        let path = RepositoryPath::parse(doc.path.clone()).map_err(|_| "INVALID_IMPORT_CATALOG")?;
        let entry = tree.get(path.as_str()).ok_or("INVALID_IMPORT_CATALOG")?;
        if entry.mode != FileMode::Regular || entry.size > 2 * 1024 * 1024 {
            return Err("INVALID_IMPORT_CATALOG");
        }
        let text = provider
            .read_text(&head, &path)
            .await
            .map_err(|_| "IMPORT_PROVIDER_UNAVAILABLE")?;
        text_bytes = text_bytes
            .checked_add(text.len() as u64)
            .ok_or("IMPORT_BOOK_TOO_LARGE")?;
        if text_bytes > 20 * 1024 * 1024 {
            return Err("IMPORT_BOOK_TOO_LARGE");
        }
        if text.len() as u64 != entry.size {
            return Err("INVALID_IMPORT_TREE");
        }
        current.push(CurrentDocument {
            document_id: doc.document_id,
            path: doc.path,
            sha256: format!("{:x}", sha2::Sha256::digest(text.as_bytes())),
            markdown: text,
        });
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(original_bundle))
        .map_err(|_| "INVALID_EXPORT_ARCHIVE")?;
    let mut catalog_bytes = String::new();
    let catalog_entry = archive
        .by_name("proposal/catalog.json")
        .map_err(|_| "INVALID_EXPORT_ARCHIVE")?;
    if catalog_entry.size() > 2 * 1024 * 1024 {
        return Err("INVALID_EXPORT_CATALOG");
    }
    catalog_entry
        .take(2 * 1024 * 1024 + 1)
        .read_to_string(&mut catalog_bytes)
        .map_err(|_| "INVALID_EXPORT_ARCHIVE")?;
    let proposal_catalog: specspace_document_engine::catalog::Catalog =
        serde_json::from_str(&catalog_bytes).map_err(|_| "INVALID_EXPORT_CATALOG")?;
    if proposal_catalog.schema_version != 1 || proposal_catalog.documents.len() > 1000 {
        return Err("INVALID_EXPORT_CATALOG");
    }
    let exported_catalog: HashMap<String, String> = proposal_catalog
        .documents
        .into_iter()
        .map(|entry| (entry.document_id, entry.path))
        .collect();
    let mut exported = Vec::new();
    for file in &manifest.files {
        let entry = archive
            .by_name(&file.proposal_path)
            .map_err(|_| "INVALID_EXPORT_ARCHIVE")?;
        if entry.size() > 2 * 1024 * 1024 {
            return Err("INVALID_EXPORT_ARCHIVE");
        }
        let mut text = String::new();
        entry
            .take(2 * 1024 * 1024 + 1)
            .read_to_string(&mut text)
            .map_err(|_| "INVALID_EXPORT_ARCHIVE")?;
        if format!("{:x}", sha2::Sha256::digest(text.as_bytes())) != file.proposal_sha256 {
            return Err("INVALID_EXPORT_HASH");
        }
        exported.push(ExportedDocument {
            document_id: file.document_id.clone(),
            path: file.repository_path.clone(),
            sha256: file.proposal_sha256.clone(),
            markdown: text,
        });
    }
    Ok((
        head.as_str().to_owned(),
        exported,
        current,
        exported_catalog,
    ))
}
#[allow(clippy::result_large_err)]
async fn load_bundle(
    state: &AppState,
    bundle: Uuid,
    storage: &dyn BundleObjectStore,
) -> Result<(BundleManifest, Vec<u8>), Response> {
    let row:Option<(serde_json::Value,String)>=sqlx::query_as("SELECT manifest,storage_key FROM export_bundles WHERE id=$1 AND status='READY' AND expires_at>clock_timestamp()").bind(bundle).fetch_optional(&state.database).await.map_err(|_|problem(StatusCode::SERVICE_UNAVAILABLE,"IMPORT_UNAVAILABLE"))?;
    let Some((manifest, key)) = row else {
        return Err(problem(StatusCode::NOT_FOUND, "BUNDLE_NOT_FOUND"));
    };
    let manifest = serde_json::from_value(manifest)
        .map_err(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "INVALID_BUNDLE_MANIFEST"))?;
    let bytes = storage
        .get(&key, MAX_UPLOAD)
        .await
        .map_err(|_| problem(StatusCode::NOT_FOUND, "BUNDLE_NOT_FOUND"))?;
    Ok((manifest, bytes))
}
fn git_blob_hash(bytes: &[u8], length: usize) -> String {
    let mut digest = sha1::Sha1::new();
    use sha1::Digest;
    digest.update(format!("blob {}\0", bytes.len()).as_bytes());
    digest.update(bytes);
    let hash = format!("{:x}", digest.finalize());
    hash.chars().take(length).collect()
}

fn expected_import_tree(
    before: &[specspace_git_adapter::FileEntry],
    changes: &[specspace_git_adapter::FileChange],
    sha_length: usize,
) -> Result<serde_json::Value, &'static str> {
    use specspace_git_adapter::{FileChange, FileMode};
    let mut tree = HashMap::new();
    for entry in before {
        let path = entry.path.as_str().to_owned();
        let value = ExpectedTreeEntry {
            path: path.clone(),
            blob_sha: entry.blob_sha.as_str().to_owned(),
            size: entry.size,
            mode: match entry.mode {
                FileMode::Regular => "REGULAR",
                FileMode::Executable => "EXECUTABLE",
            }
            .into(),
        };
        if tree.insert(path, value).is_some() {
            return Err("INVALID_IMPORT_TREE");
        }
    }
    for change in changes {
        match change {
            FileChange::Delete { path } => {
                tree.remove(path.as_str());
            }
            FileChange::Put { path, content } => {
                tree.insert(
                    path.as_str().to_owned(),
                    ExpectedTreeEntry {
                        path: path.as_str().to_owned(),
                        blob_sha: git_blob_hash(content, sha_length),
                        size: content.len() as u64,
                        mode: "REGULAR".into(),
                    },
                );
            }
        }
    }
    let mut entries: Vec<_> = tree.into_values().collect();
    if entries.len() > 50_000 {
        return Err("IMPORT_BOOK_TOO_LARGE");
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let value = serde_json::to_value(entries).map_err(|_| "INVALID_IMPORT_TREE")?;
    if serde_json::to_vec(&value)
        .map_err(|_| "INVALID_IMPORT_TREE")?
        .len()
        > 4 * 1024 * 1024
    {
        return Err("IMPORT_BOOK_TOO_LARGE");
    }
    Ok(value)
}

async fn find_recovered_import_commit<P: ImportRecoveryProvider + ?Sized>(
    provider: &P,
    operation: Uuid,
    actor: Uuid,
    expected: &specspace_git_adapter::CommitSha,
    observed: &specspace_git_adapter::CommitSha,
    expected_tree: &[ExpectedTreeEntry],
) -> Option<specspace_git_adapter::CommitSha> {
    use specspace_git_adapter::FileMode;
    let mut pending = std::collections::VecDeque::from([observed.clone()]);
    let mut visited = std::collections::HashSet::new();
    while let Some(cursor) = pending.pop_front() {
        if !visited.insert(cursor.clone()) || cursor == *expected {
            continue;
        }
        if visited.len() > 500 {
            return None;
        }
        let receipt = provider.commit_receipt(&cursor).await.ok()?;
        if receipt.matches_operation(operation, actor, expected) {
            let entries = provider.list_files(&cursor).await.ok()?;
            let mut actual: Vec<_> = entries
                .into_iter()
                .map(|entry| ExpectedTreeEntry {
                    path: entry.path.as_str().to_owned(),
                    blob_sha: entry.blob_sha.as_str().to_owned(),
                    size: entry.size,
                    mode: match entry.mode {
                        FileMode::Regular => "REGULAR",
                        FileMode::Executable => "EXECUTABLE",
                    }
                    .into(),
                })
                .collect();
            actual.sort_by(|a, b| a.path.cmp(&b.path));
            return (actual == expected_tree).then_some(cursor);
        }
        let metadata = provider.commit_metadata(&cursor).await.ok()?;
        pending.extend(metadata.parents);
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn finalize_import_database(
    state: &AppState,
    record: &specspace_infrastructure::ai_bundles::ImportSessionRecord,
    actor: Uuid,
    branch: &str,
    expected_head: &str,
    expected_version: i64,
    digest: &str,
    commit: &str,
    current_head: &str,
    selected_questions: &[ai_import::ImportedQuestion],
) -> Result<i64, &'static str> {
    let mut tx = state
        .database
        .begin()
        .await
        .map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    let scope: Option<(Uuid, i64)> = sqlx::query_as(
        "SELECT p.organization_id,p.version FROM proposals p JOIN organizations o ON o.id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$3 JOIN users u ON u.id=m.user_id JOIN ai_import_sessions s ON s.id=$4 AND s.organization_id=p.organization_id AND s.proposal_id=p.id JOIN export_bundles b ON b.id=s.bundle_id AND b.organization_id=s.organization_id WHERE p.id=$1 AND p.repository_id=$2 AND p.branch=$5 AND p.head_sha=$6 AND p.version=$7 AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND s.actor_id=$3 AND s.state='READY' AND s.preview_digest=$8 AND b.status='READY' AND b.expires_at>clock_timestamp() AND o.external_ai_export_enabled AND o.policy_version=b.policy_version AND u.status='ACTIVE' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND (p.owner_id=$3 OR p.author_id=$3 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$3 AND c.access='EDIT')) FOR UPDATE OF p,o",
    )
    .bind(record.proposal_id)
    .bind(record.repository_id)
    .bind(actor)
    .bind(record.id)
    .bind(branch)
    .bind(expected_head)
    .bind(expected_version)
    .bind(digest)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    let Some((organization, _)) = scope else {
        return Err("IMPORT_FINALIZE_PENDING");
    };
    let updated: Option<i64> = sqlx::query_scalar(
        "UPDATE proposals SET head_sha=$3,version=version+1,state='DRAFT',updated_at=clock_timestamp() WHERE id=$1 AND organization_id=$2 AND head_sha=$4 AND version=$5 RETURNING version",
    )
    .bind(record.proposal_id)
    .bind(organization)
    .bind(current_head)
    .bind(expected_head)
    .bind(expected_version)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    let Some(version) = updated else {
        return Err("IMPORT_FINALIZE_PENDING");
    };
    let operation_updated = sqlx::query("UPDATE git_operations SET state='SUCCEEDED',result_sha=$2,updated_at=clock_timestamp() WHERE id=$1 AND state IN ('RUNNING','UNKNOWN')")
        .bind(record.id).bind(commit).execute(&mut *tx).await
        .map(|result| result.rows_affected() == 1).unwrap_or(false);
    if !operation_updated {
        return Err("IMPORT_FINALIZE_PENDING");
    }
    let session_updated = sqlx::query("UPDATE ai_import_sessions SET state='APPLIED',applied_head_sha=$2 WHERE id=$1 AND actor_id=$3 AND state='READY' AND preview_digest=$4")
        .bind(record.id).bind(commit).bind(actor).bind(digest).execute(&mut *tx).await
        .map(|result| result.rows_affected() == 1).unwrap_or(false);
    if !session_updated {
        return Err("IMPORT_FINALIZE_PENDING");
    }
    specspace_infrastructure::product_questions::PgProductQuestions::import_selected_in_transaction(
        &mut tx,
        actor,
        record.proposal_id,
        record.id,
        selected_questions,
    )
    .await
    .map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,operation_id,result) VALUES($1,$2,$3,'AI_IMPORT_APPLIED',$4,$5,$6,$7,'VERIFIED')")
        .bind(Uuid::new_v4()).bind(organization).bind(actor).bind(record.proposal_id)
        .bind(expected_head).bind(commit).bind(record.id).execute(&mut *tx).await
        .map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_CONTENT_CHANGED',$3,$4)")
        .bind(Uuid::new_v4()).bind(organization).bind(record.proposal_id)
        .bind(serde_json::json!({"operation_id":record.id,"before_head_sha":expected_head,"head_sha":current_head,"import_commit_sha":commit,"proposal_version":version,"invalidate_review":true}))
        .execute(&mut *tx).await.map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    tx.commit().await.map_err(|_| "IMPORT_FINALIZE_PENDING")?;
    Ok(version)
}
fn catalog_after_import(
    original_order: &[String],
    actions: &[ai_import::PlannedAction],
    selected_action_ids: &[String],
    documents: &HashMap<String, (String, String)>,
) -> Option<Vec<specspace_document_engine::catalog::CatalogEntry>> {
    use ai_import::PlannedAction;

    let explicit_order = actions.iter().enumerate().find_map(|(index, action)| {
        if !selected_action_ids
            .iter()
            .any(|selected| selected == &index.to_string())
        {
            return None;
        }
        if let PlannedAction::ReorderCatalog { document_ids } = action {
            Some(document_ids.clone())
        } else {
            None
        }
    });
    let has_explicit_order = explicit_order.is_some();
    let mut ordered_ids: Vec<String> = explicit_order.unwrap_or_else(|| {
        original_order
            .iter()
            .filter(|id| documents.contains_key(*id))
            .cloned()
            .collect()
    });
    for (index, action) in actions.iter().enumerate() {
        if !selected_action_ids
            .iter()
            .any(|selected| selected == &index.to_string())
        {
            continue;
        }
        if !has_explicit_order
            && let PlannedAction::Create { document_id, .. } = action
            && !ordered_ids.contains(document_id)
        {
            ordered_ids.push(document_id.clone());
        }
    }
    let ordered_set: std::collections::HashSet<_> = ordered_ids.iter().collect();
    if ordered_set.len() != documents.len()
        || documents
            .keys()
            .any(|document_id| !ordered_set.contains(document_id))
    {
        return None;
    }
    ordered_ids
        .into_iter()
        .map(|document_id| {
            let (path, _) = documents.get(&document_id)?;
            Some(specspace_document_engine::catalog::CatalogEntry {
                document_id,
                path: path.clone(),
            })
        })
        .collect()
}

fn render_actions(plan: &ai_import::ImportPlan, current: &[CurrentDocument]) -> Vec<PreviewAction> {
    use ai_import::PlannedAction::*;
    plan.actions
        .iter()
        .enumerate()
        .map(|(i, action)| {
            let (kind, path, from, id, after) = match action {
                Create {
                    path,
                    document_id,
                    markdown,
                } => (
                    "create",
                    path.clone(),
                    None,
                    document_id.clone(),
                    Some(markdown.clone()),
                ),
                Update {
                    path,
                    document_id,
                    markdown,
                } => (
                    "update",
                    path.clone(),
                    None,
                    document_id.clone(),
                    Some(markdown.clone()),
                ),
                Delete { path, document_id } => {
                    ("delete", path.clone(), None, document_id.clone(), None)
                }
                Rename {
                    from_path,
                    path,
                    document_id,
                    markdown,
                } => (
                    "rename",
                    path.clone(),
                    Some(from_path.clone()),
                    document_id.clone(),
                    Some(markdown.clone()),
                ),
                ReorderCatalog { document_ids } => (
                    "catalog order",
                    ".specspace/catalog.json".to_owned(),
                    None,
                    "BOOK".to_owned(),
                    Some(document_ids.join(" → ")),
                ),
            };
            let before = if kind == "catalog order" {
                Some(
                    current
                        .iter()
                        .map(|doc| doc.document_id.as_str())
                        .collect::<Vec<_>>()
                        .join(" → "),
                )
            } else {
                current
                    .iter()
                    .find(|doc| doc.document_id == id)
                    .map(|doc| doc.markdown.clone())
            };
            let action_id = format!("{}", i);
            PreviewAction {
                action_id,
                action: kind.into(),
                path,
                from_path: from,
                document_id: id,
                before,
                after,
                requires_delete_confirmation: kind == "delete",
            }
        })
        .collect()
}

fn conflict_details(
    changes: &[u8],
    files: &HashMap<String, Vec<u8>>,
    path: &str,
    current: &[CurrentDocument],
    exported: &[ExportedDocument],
) -> Vec<ImportConflict> {
    let Ok(changes) = serde_json::from_slice::<ai_import::Changes>(changes) else {
        return vec![];
    };
    changes
        .operations
        .into_iter()
        .filter_map(|operation| {
            use ai_import::ChangeOperation::*;
            let (id, change_path, content_path) = match operation {
                Update {
                    path,
                    document_id,
                    content_path,
                    ..
                } => (document_id, path, Some(content_path)),
                Delete {
                    path, document_id, ..
                } => (document_id, path, None),
                Rename {
                    from_path,
                    document_id,
                    content_path,
                    ..
                } => (document_id, from_path, Some(content_path)),
                Create { .. } => (String::new(), String::new(), None),
                ReorderCatalog { .. } => return None,
            };
            if change_path != path {
                return None;
            }
            let base = exported
                .iter()
                .find(|doc| doc.document_id == id)
                .map(|doc| doc.markdown.clone());
            let ours = current
                .iter()
                .find(|doc| doc.document_id == id)
                .map(|doc| doc.markdown.clone());
            let proposed = content_path
                .and_then(|name| files.get(&name))
                .and_then(|bytes| String::from_utf8(bytes.clone()).ok());
            Some(ImportConflict {
                path: path.into(),
                base,
                current: ours,
                proposed,
            })
        })
        .collect()
}
fn plan_digest(plan: &ai_import::ImportPlan, head: &str) -> String {
    let mut hash = sha2::Sha256::new();
    hash.update(head);
    hash.update(&plan.result_sha256);
    for action in &plan.actions {
        match action {
            ai_import::PlannedAction::Create {
                path,
                document_id,
                markdown,
            } => {
                hash.update(b"create");
                hash.update(path);
                hash.update(document_id);
                hash.update(markdown)
            }
            ai_import::PlannedAction::ReorderCatalog { document_ids } => {
                hash.update(b"catalog-order");
                for document_id in document_ids {
                    hash.update((document_id.len() as u64).to_be_bytes());
                    hash.update(document_id);
                }
            }
            ai_import::PlannedAction::Update {
                path,
                document_id,
                markdown,
            } => {
                hash.update(b"update");
                hash.update(path);
                hash.update(document_id);
                hash.update(markdown)
            }
            ai_import::PlannedAction::Delete { path, document_id } => {
                hash.update(b"delete");
                hash.update(path);
                hash.update(document_id)
            }
            ai_import::PlannedAction::Rename {
                from_path,
                path,
                document_id,
                markdown,
            } => {
                hash.update(b"rename");
                hash.update(from_path);
                hash.update(path);
                hash.update(document_id);
                hash.update(markdown)
            }
        }
    }
    format!("{:x}", hash.finalize())
}

fn result_hash(result: &[u8], changes: &[u8], files: &HashMap<String, Vec<u8>>) -> String {
    let mut digest = sha2::Sha256::new();
    digest.update(result);
    digest.update(changes);
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_by_key(|(path, _)| *path);
    for (path, bytes) in ordered {
        digest.update(path.as_bytes());
        digest.update(sha2::Sha256::digest(bytes));
    }
    format!("{:x}", digest.finalize())
}

fn import_error(error: ai_import::ImportError) -> Response {
    let (code, message) = match error {
        ai_import::ImportError::UnsupportedSchema => (
            "UNSUPPORTED_RESULT_SCHEMA",
            "גרסת התוצאה אינה נתמכת. הגרסאות הנתמכות כעת: 1.0. אפשר לבקש מהכלי להפיק את התוצאה מחדש לפי קובץ result.json שבחבילת הייצוא.",
        ),
        ai_import::ImportError::TooLarge => (
            "IMPORT_TOO_LARGE",
            "תוצאת הייבוא חורגת ממגבלת הגודל או ממספר הקבצים. צמצמו את התוצאה ונסו שוב.",
        ),
        ai_import::ImportError::MissingFile(_) => (
            "IMPORT_FILE_MISSING",
            "קובץ שמוצהר ב־changes.json חסר. הוסיפו אותו לתיקיית files או הסירו את הפעולה שמפנה אליו.",
        ),
        ai_import::ImportError::ExtraFile(_) => (
            "IMPORT_FILE_EXTRA",
            "נמצא קובץ שלא הוצהר בשינויים. עדכנו את changes.json או הסירו את הקובץ העודף.",
        ),
        ai_import::ImportError::HashMismatch(_) => (
            "IMPORT_HASH_MISMATCH",
            "תוכן הבסיס אינו תואם לייצוא. הפיקו תוצאה חדשה מחבילת הייצוא המקורית.",
        ),
        ai_import::ImportError::Conflict(_) => (
            "IMPORT_CONFLICT",
            "השינוי מתנגש עם תוכן קיים. התאימו את ההצעה לתוכן הנוכחי ונסו שוב.",
        ),
        ai_import::ImportError::InvalidPath => (
            "INVALID_IMPORT_PATH",
            "נתיב באחד מקובצי התוצאה אינו מותר. השתמשו רק בנתיבי המסמכים שמופיעים בחבילת הייצוא.",
        ),
        ai_import::ImportError::ForbiddenPath => (
            "PATH_FORBIDDEN",
            "תוצאת AI יכולה לשנות רק מסמכי אפיון. שינוי קובצי מדיניות, הרשאות או CI אסור.",
        ),
        ai_import::ImportError::InvalidIdentity => (
            "INVALID_IMPORT_IDENTITY",
            "זהות החבילה, ההצעה או המסמך אינה תואמת לייצוא. בדקו שאתם מחזירים תוצאה לאותה הצעה ולחבילה שנבחרה.",
        ),
        ai_import::ImportError::InvalidDocument(_) => (
            "INVALID_IMPORT_DOCUMENT",
            "מבנה התוכן באחד הקבצים אינו תקין. תקנו אותו לפי התבנית בחבילת הייצוא ונסו שוב.",
        ),
        ai_import::ImportError::InvalidChanges => (
            "INVALID_IMPORT_RESULT",
            "result.json או changes.json אינם תואמים למבנה הנדרש. אין תיקון אוטומטי; בדקו את הקבצים מול התבניות בחבילת הייצוא.",
        ),
    };
    proposals::problem(StatusCode::UNPROCESSABLE_ENTITY, code, message, false, None)
}
fn bundle_error(error: BundleExportError) -> Response {
    match error {
        BundleExportError::NotFound => problem(StatusCode::NOT_FOUND, "NOT_FOUND"),
        BundleExportError::Stale => problem(StatusCode::CONFLICT, "IMPORT_CONTEXT_CHANGED"),
        _ => problem(StatusCode::SERVICE_UNAVAILABLE, "IMPORT_UNAVAILABLE"),
    }
}
fn problem(status: StatusCode, code: &'static str) -> Response {
    proposals::problem(status, code, "לא ניתן לעבד את תוצאת הייבוא.", false, None)
}
#[allow(clippy::result_large_err)]
async fn scope(
    state: &AppState,
    headers: &HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
) -> Result<(Uuid, Uuid, Uuid), Response> {
    let actor = auth::authenticate(state, headers)
        .await
        .map_err(IntoResponse::into_response)?;
    auth::verify_actor(headers, &actor).map_err(IntoResponse::into_response)?;
    auth::verify_write(state, headers, &actor).map_err(IntoResponse::into_response)?;
    let Ok(Path((proposal, bundle))) = path else {
        return Err(proposals::invalid_query());
    };
    Ok((actor.user_id, proposal, bundle))
}
#[allow(clippy::result_large_err)]
async fn session_scope(
    state: &AppState,
    headers: &HeaderMap,
    path: Result<Path<(Uuid, Uuid)>, axum::extract::rejection::PathRejection>,
) -> Result<(Uuid, Uuid, Uuid), Response> {
    let actor = auth::authenticate(state, headers)
        .await
        .map_err(IntoResponse::into_response)?;
    auth::verify_actor(headers, &actor).map_err(IntoResponse::into_response)?;
    let Ok(Path((proposal, session))) = path else {
        return Err(proposals::invalid_query());
    };
    Ok((actor.user_id, proposal, session))
}

#[cfg(test)]
mod import_recovery_tests {
    use super::*;
    use specspace_git_adapter::{CommitMetadata, CommitReceipt, FileEntry, FileMode};
    use std::sync::Mutex;

    #[test]
    fn conflict_preview_retains_exported_current_and_proposed_text() {
        let changes = serde_json::json!({"operations":[{
            "action":"update",
            "path":"docs/a.md",
            "document_id":"DOC-A",
            "expected_export_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "content_path":"files/docs/a.md",
            "reason":"Resolve the changed paragraph"
        }]});
        let files = HashMap::from([("files/docs/a.md".into(), b"proposed text".to_vec())]);
        let conflicts = conflict_details(
            &serde_json::to_vec(&changes).unwrap(),
            &files,
            "docs/a.md",
            &[CurrentDocument {
                document_id: "DOC-A".into(),
                path: "docs/a.md".into(),
                sha256: "b".repeat(64),
                markdown: "current text".into(),
            }],
            &[ExportedDocument {
                document_id: "DOC-A".into(),
                path: "docs/a.md".into(),
                sha256: "a".repeat(64),
                markdown: "exported text".into(),
            }],
        );
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].path, "docs/a.md");
        assert_eq!(conflicts[0].base.as_deref(), Some("exported text"));
        assert_eq!(conflicts[0].current.as_deref(), Some("current text"));
        assert_eq!(conflicts[0].proposed.as_deref(), Some("proposed text"));
    }

    #[test]
    fn imported_catalog_keeps_book_order_and_appends_selected_creations() {
        use ai_import::PlannedAction;

        let original = vec!["DOC-C".into(), "DOC-A".into(), "DOC-B".into()];
        let actions = vec![
            PlannedAction::Rename {
                from_path: "docs/c.md".into(),
                path: "docs/renamed-c.md".into(),
                document_id: "DOC-C".into(),
                markdown: String::new(),
            },
            PlannedAction::Delete {
                path: "docs/a.md".into(),
                document_id: "DOC-A".into(),
            },
            PlannedAction::Create {
                path: "docs/a-new.md".into(),
                document_id: "DOC-D".into(),
                markdown: String::new(),
            },
        ];
        let selected = vec!["0".into(), "1".into(), "2".into()];
        let documents = HashMap::from([
            ("DOC-C".into(), ("docs/renamed-c.md".into(), String::new())),
            ("DOC-B".into(), ("docs/b.md".into(), String::new())),
            ("DOC-D".into(), ("docs/a-new.md".into(), String::new())),
        ]);

        let catalog = catalog_after_import(&original, &actions, &selected, &documents).unwrap();
        let actual: Vec<_> = catalog
            .iter()
            .map(|entry| (entry.document_id.as_str(), entry.path.as_str()))
            .collect();
        assert_eq!(
            actual,
            vec![
                ("DOC-C", "docs/renamed-c.md"),
                ("DOC-B", "docs/b.md"),
                ("DOC-D", "docs/a-new.md"),
            ]
        );
    }

    #[test]
    fn selected_catalog_reorder_applies_only_to_the_complete_resulting_book() {
        use ai_import::PlannedAction;

        let actions = vec![PlannedAction::ReorderCatalog {
            document_ids: vec!["DOC-B".into(), "DOC-A".into()],
        }];
        let documents = HashMap::from([
            ("DOC-A".into(), ("docs/a.md".into(), String::new())),
            ("DOC-B".into(), ("docs/b.md".into(), String::new())),
        ]);
        let reordered = catalog_after_import(
            &["DOC-A".into(), "DOC-B".into()],
            &actions,
            &["0".into()],
            &documents,
        )
        .unwrap();
        assert_eq!(reordered[0].document_id, "DOC-B");
        assert_eq!(reordered[1].document_id, "DOC-A");

        let incomplete = HashMap::from([("DOC-A".into(), ("docs/a.md".into(), String::new()))]);
        assert!(
            catalog_after_import(&["DOC-A".into()], &actions, &["0".into()], &incomplete).is_none()
        );
    }

    struct Node {
        parents: Vec<specspace_git_adapter::CommitSha>,
        message: String,
        files: Vec<FileEntry>,
    }
    #[derive(Default)]
    struct History(Mutex<HashMap<String, Node>>);

    impl ImportRecoveryProvider for History {
        async fn commit_receipt(
            &self,
            commit: &specspace_git_adapter::CommitSha,
        ) -> Result<CommitReceipt, specspace_git_adapter::GitError> {
            let nodes = self.0.lock().unwrap();
            let node = nodes
                .get(commit.as_str())
                .ok_or(specspace_git_adapter::GitError::FileMissing)?;
            Ok(CommitReceipt {
                sha: commit.clone(),
                tree: specspace_git_adapter::CommitSha::parse("f".repeat(40)).unwrap(),
                parents: node.parents.clone(),
                committed_at: "2026-12-05T00:00:00Z".parse().unwrap(),
                message: node.message.clone(),
            })
        }
        async fn commit_metadata(
            &self,
            commit: &specspace_git_adapter::CommitSha,
        ) -> Result<CommitMetadata, specspace_git_adapter::GitError> {
            let nodes = self.0.lock().unwrap();
            let node = nodes
                .get(commit.as_str())
                .ok_or(specspace_git_adapter::GitError::FileMissing)?;
            Ok(CommitMetadata {
                sha: commit.clone(),
                committed_at: "2026-12-05T00:00:00Z".parse().unwrap(),
                parents: node.parents.clone(),
            })
        }
        async fn list_files(
            &self,
            commit: &specspace_git_adapter::CommitSha,
        ) -> Result<Vec<FileEntry>, specspace_git_adapter::GitError> {
            self.0
                .lock()
                .unwrap()
                .get(commit.as_str())
                .map(|node| node.files.clone())
                .ok_or(specspace_git_adapter::GitError::FileMissing)
        }
    }

    fn sha(byte: char) -> specspace_git_adapter::CommitSha {
        specspace_git_adapter::CommitSha::parse(byte.to_string().repeat(40)).unwrap()
    }
    fn sha_text(commit: &specspace_git_adapter::CommitSha) -> String {
        commit.as_str().to_owned()
    }
    fn file(blob: char) -> FileEntry {
        FileEntry {
            path: specspace_domain::RepositoryPath::parse("docs/a.md").unwrap(),
            blob_sha: sha(blob),
            size: 5,
            mode: FileMode::Regular,
        }
    }

    #[tokio::test]
    async fn recovery_finds_exact_import_receipt_behind_unrelated_and_merge_commits() {
        let expected = sha('a');
        let imported = sha('b');
        let observed = sha('c');
        let side = sha('d');
        let operation = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let history = History::default();
        let valid_message = format!(
            "Import reviewed AI result\n\nSpecSpace-Operation: {operation}\nSpecSpace-Actor: {actor}"
        );
        {
            let mut nodes = history.0.lock().unwrap();
            nodes.insert(
                sha_text(&expected),
                Node {
                    parents: vec![],
                    message: "base".into(),
                    files: vec![file('e')],
                },
            );
            nodes.insert(
                sha_text(&imported),
                Node {
                    parents: vec![expected.clone()],
                    message: valid_message,
                    files: vec![file('f')],
                },
            );
            nodes.insert(
                sha_text(&side),
                Node {
                    parents: vec![expected],
                    message: "unrelated".into(),
                    files: vec![file('e')],
                },
            );
            nodes.insert(
                sha_text(&observed),
                Node {
                    parents: vec![imported.clone(), side],
                    message: "merge unrelated work".into(),
                    files: vec![file('f')],
                },
            );
        }
        let expected_tree = vec![ExpectedTreeEntry {
            path: "docs/a.md".into(),
            blob_sha: "f".repeat(40),
            size: 5,
            mode: "REGULAR".into(),
        }];
        assert_eq!(
            find_recovered_import_commit(
                &history,
                operation,
                actor,
                &sha('a'),
                &observed,
                &expected_tree
            )
            .await,
            Some(imported)
        );
    }

    #[tokio::test]
    async fn recovery_rejects_matching_operation_receipt_with_different_tree() {
        let expected = sha('a');
        let imported = sha('b');
        let observed = sha('c');
        let operation = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let history = History::default();
        let message = format!(
            "Import reviewed AI result\n\nSpecSpace-Operation: {operation}\nSpecSpace-Actor: {actor}"
        );
        {
            let mut nodes = history.0.lock().unwrap();
            nodes.insert(
                sha_text(&expected),
                Node {
                    parents: vec![],
                    message: "base".into(),
                    files: vec![file('e')],
                },
            );
            nodes.insert(
                sha_text(&imported),
                Node {
                    parents: vec![expected.clone()],
                    message,
                    files: vec![file('f')],
                },
            );
            nodes.insert(
                sha_text(&observed),
                Node {
                    parents: vec![imported],
                    message: "later".into(),
                    files: vec![file('f')],
                },
            );
        }
        let wrong_tree = vec![ExpectedTreeEntry {
            path: "docs/a.md".into(),
            blob_sha: "1".repeat(40),
            size: 5,
            mode: "REGULAR".into(),
        }];
        assert_eq!(
            find_recovered_import_commit(
                &history,
                operation,
                actor,
                &expected,
                &observed,
                &wrong_tree
            )
            .await,
            None
        );
    }
}
