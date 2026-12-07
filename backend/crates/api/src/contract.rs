use utoipa::{
    Modify, OpenApi,
    openapi::security::{ApiKey, ApiKeyValue, SecurityScheme},
};

#[derive(OpenApi)]
#[openapi(
    info(title = "SpecSpace API", version = "0.1.0"),
    paths(crate::restoration_proposal::create, crate::restoration_proposal::job_status, crate::restoration_proposal::recover, crate::ai_bundle_exports::preview, crate::ai_bundle_exports::reserve, crate::ai_bundle_exports::renew, crate::ai_bundle_exports::status, crate::ai_bundle_exports::download, crate::ai_imports::upload_zip, crate::ai_imports::upload_files, crate::ai_imports::preview, crate::ai_imports::apply, crate::restoration_preview::preview, crate::merge_history::history, crate::proposal_lifecycle::close, crate::proposal_lifecycle::reopen, crate::delivery::transition, crate::ref_refresh::request, crate::ref_refresh::status, crate::base_update::request, crate::base_update::conflict_summary, crate::base_update::conflict_content, crate::github_webhooks::receive, crate::check_operations::page, crate::check_operations::read, crate::check_operations::recover, crate::native_enforcement::read, crate::product_questions::list, crate::product_questions::history, crate::product_questions::create, crate::product_questions::change, crate::review_readiness::stored, crate::unit_approvals::page, crate::unit_approvals::approve, crate::review_visits::coverage, crate::review_visits::source, crate::review_visits::acknowledge, crate::discussions::open, crate::discussions::mutate, crate::discussions::threads, crate::discussions::comments, crate::official_reviews::history, crate::official_reviews::record, crate::merge::reserve, crate::comparisons::media::before, crate::comparisons::media::read, crate::comparisons::shared::raw, crate::comparisons::shared::page, crate::comparisons::shared::unit, crate::comparisons::shared::image, crate::reviews::submit, crate::reviews::history, crate::reviews::pr_status, crate::reviews::recover_pr, crate::reviews::snapshot, crate::reviews::files, crate::reviews::documents, crate::reviews::units, crate::reviews::media, crate::review_configuration::read, crate::review_configuration::update, crate::review_configuration::candidates, crate::live, crate::ready, crate::auth::login, crate::auth::availability, crate::auth::callback, crate::auth::logout, crate::auth::me,
        crate::discussions::provider_comments, crate::discussions::provider_comments_status, crate::discussions::retry_provider_comment, crate::specification::repositories, crate::specification::specification, crate::specification::document, crate::specification::find, crate::specification::asset,
        crate::specification::highlights, crate::development_repositories::register, crate::external_export_policy::read, crate::external_export_policy::update, crate::proposals::create, crate::proposals::job_status, crate::proposal_reads::list, crate::proposal_reads::detail, crate::proposal_reads::options, crate::creation_context::prepare,
        crate::proposal_content::specification, crate::proposal_content::document, crate::proposal_content::find, crate::proposal_content::highlights, crate::proposal_content::asset,
        crate::comparisons::read, crate::comparisons::image::read, crate::comparisons::raw::read, crate::comparisons::readable::page, crate::comparisons::readable::unit, crate::saves::submit, crate::drafts::read, crate::drafts::save, crate::drafts::discard, crate::editor::model, crate::editor::preview,
        crate::editor::source_mode::read, crate::editor::source_mode::preview),
    components(schemas(crate::restoration_proposal::RestoreProposalRequest, crate::restoration_proposal::RestorationRecoveryRequest, crate::ai_bundle_exports::ExportRequest, crate::ai_bundle_exports::ExportPreview, crate::ai_bundle_exports::ExportAccepted, crate::ai_bundle_exports::ExportStatus, crate::ai_bundle_exports::ExportDownload, crate::ai_imports::FolderUpload, crate::ai_imports::ApplyRequest, crate::ai_imports::Staged, crate::ai_imports::Preview, crate::ai_imports::PreviewAction, crate::ai_imports::ImportConflict, crate::restoration_preview::PreviewRequest, crate::restoration_preview::PreviewChange, crate::restoration_preview::RestorationPreview, crate::merge_history::MergeHistoryItem, crate::base_update::RefreshBaseAccepted, crate::base_update::RefreshBaseBody, crate::base_update::ConflictSummary, crate::base_update::ConflictContent, crate::base_update::ConflictContentQuery, specspace_application::unit_approval::UnitApprovalPageRequest, specspace_application::review_visits::ReviewCoverageRequest, specspace_application::review_visits::ReviewSourceRequest,crate::comparisons::media::ReviewBeforeMediaEvidence, crate::comparisons::media::ReviewMediaEvidence, crate::comparisons::image::ImageEvidence, crate::Health, crate::ErrorBody, crate::ApiError, crate::auth::Profile, crate::auth::Membership, crate::auth::ProfileCapabilities,
        crate::auth::AuthAvailability, specspace_application::discussion::read::ProviderConversationComment, specspace_application::discussion::read::ProviderConversationSyncStatus, specspace_application::discussion::read::DiscussionProviderDelivery, specspace_application::delivery::DeliveryTransitionRequest, specspace_application::delivery::RegisteredDevelopmentRepository, crate::development_repositories::RegistrationRequest, crate::external_export_policy::ExternalExportPolicy, crate::external_export_policy::UpdateExternalExportPolicy, specspace_document_engine::find::MatchWindow)),
    modifiers(&SessionSecurity)
)]
pub struct ApiDoc;

struct SessionSecurity;

impl Modify for SessionSecurity {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        openapi.info.license = None;
        if let Some(components) = &mut openapi.components {
            components.add_security_scheme(
                "githubWebhookSignature",
                SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-Hub-Signature-256"))),
            );
            components.add_security_scheme(
                "sessionCookie",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(
                    "__Host-specspace-session",
                ))),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_operations_do_not_collide_with_file_categories() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &document["components"]["schemas"];
        assert_eq!(
            schemas["RawSegment"]["properties"]["kind"]["$ref"],
            "#/components/schemas/RawDiffKind"
        );
        assert_eq!(
            schemas["RawDiffKind"]["enum"],
            serde_json::json!(["equal", "delete", "insert"])
        );
        assert_eq!(
            schemas["Kind"]["enum"],
            serde_json::json!(["document", "asset", "catalog", "other"])
        );
    }

    #[test]
    fn operation_ids_are_unique_for_generated_clients() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let mut ids = std::collections::HashSet::new();
        for path in document["paths"].as_object().unwrap().values() {
            for operation in path.as_object().unwrap().values() {
                if let Some(id) = operation["operationId"].as_str() {
                    assert!(ids.insert(id), "duplicate OpenAPI operationId {id}");
                }
            }
        }
    }

    #[test]
    fn development_repository_registration_requires_session_and_records_verified_fields() {
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let operation = &document["paths"]["/api/v1/organizations/{organization}/development-repositories"]
            ["post"];
        assert_eq!(operation["operationId"], "registerDevelopmentRepository");
        assert_eq!(
            operation["security"][0]["sessionCookie"],
            serde_json::json!([])
        );
        assert!(
            operation["responses"]["201"]["content"]["application/json"]["schema"]["$ref"]
                .as_str()
                .is_some_and(|reference| reference.ends_with("/RegisteredDevelopmentRepository"))
        );
        let properties = &document["components"]["schemas"]["RegistrationRequest"]["properties"];
        assert_eq!(properties["remote_id"]["type"], "integer");
        assert_eq!(properties["installation_id"]["type"], "integer");
        assert_eq!(properties["github_full_name"]["type"], "string");
    }
}
