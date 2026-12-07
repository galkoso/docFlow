//! Durable admission for proposal-scoped AI bundle exports.
//! Git and object storage work must happen only after this reservation commits.
use serde::Serialize;
use sha2::{Digest, Sha256};
use specspace_application::{
    ai_bundle::{BUNDLE_SCHEMA_VERSION, BundleCoverageIndex, BundleScope, INSTRUCTIONS_VERSION},
    proposal::IdempotencyKey,
};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const PROPOSAL_CONTEXT_SQL: &str = "SELECT jsonb_build_object('title',p.title,'description',p.description,'ui_impact',p.ui_impact,'ui_impact_reason',p.ui_impact_reason,'product_questions',COALESCE((SELECT jsonb_agg(item ORDER BY sequence) FROM (SELECT q.sequence,jsonb_build_object('id',q.id,'text',r.question_text,'blocking',r.blocking,'state',r.state,'answer',r.answer,'source',q.source) AS item FROM product_questions q JOIN LATERAL (SELECT question_text,blocking,state,answer FROM product_question_revisions WHERE organization_id=q.organization_id AND proposal_id=q.proposal_id AND question_id=q.id ORDER BY version DESC LIMIT 1) r ON true WHERE q.organization_id=p.organization_id AND q.proposal_id=p.id ORDER BY q.sequence DESC LIMIT 500) questions),'[]'::jsonb)) FROM proposals p WHERE p.organization_id=$1 AND p.id=$2";

#[derive(Debug, PartialEq, Eq)]
pub enum BundleExportError {
    Invalid,
    NotFound,
    Forbidden,
    PolicyDisabled,
    Stale,
    IdempotencyMismatch,
    Unavailable,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BundleExportTicket {
    pub bundle_id: Uuid,
    pub proposal_id: Uuid,
    pub job_id: Uuid,
    pub state: String,
    pub replayed: bool,
}

#[derive(Clone, Debug)]
pub struct BundleExportRequest {
    pub proposal_id: Uuid,
    pub actor_id: Uuid,
    pub expected_head_sha: String,
    pub scope: BundleScope,
    pub related_document_ids: Vec<String>,
    pub coverage_index: Option<BundleCoverageIndex>,
}

#[derive(FromRow)]
struct Existing {
    id: Uuid,
    job_id: Uuid,
    request_hash: String,
    status: String,
}

#[derive(FromRow)]
struct ExportScope {
    organization_id: Uuid,
    repository_id: Uuid,
    role: String,
    state: String,
    branch: String,
    base_sha: Option<String>,
    head_sha: Option<String>,
    policy_version: i64,
    external_ai_export_enabled: bool,
}

#[derive(FromRow)]
struct RenewalSource {
    organization_id: Uuid,
    role: String,
    proposal_state: String,
    proposal_branch: String,
    policy_version: i64,
    source_branch: String,
    source_base_sha: String,
    source_head_sha: String,
    scope: String,
    related_document_ids: serde_json::Value,
    source_policy_version: i64,
    proposal_context: serde_json::Value,
    external_ai_export_enabled: bool,
}

pub struct PgAiBundles {
    pool: PgPool,
}
impl PgAiBundles {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub async fn reserve(
        &self,
        request: &BundleExportRequest,
        key: &IdempotencyKey,
    ) -> Result<BundleExportTicket, BundleExportError> {
        if request.proposal_id.is_nil()
            || request.actor_id.is_nil()
            || !valid_sha(&request.expected_head_sha)
            || request.related_document_ids.len() > 1000
            || request.coverage_index.as_ref().is_some_and(|index| {
                request.scope != BundleScope::Related
                    || !index.validate_for_group(&request.related_document_ids)
            })
        {
            return Err(BundleExportError::Invalid);
        }
        let mut related = request.related_document_ids.clone();
        related.sort_by_key(|v| v.to_lowercase());
        if related
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 200 || id.chars().any(char::is_control))
            || related
                .windows(2)
                .any(|pair| pair[0].eq_ignore_ascii_case(&pair[1]))
            || (request.scope == BundleScope::Full && !related.is_empty())
            || (request.scope == BundleScope::Related && related.is_empty())
        {
            return Err(BundleExportError::Invalid);
        }
        let scope = match request.scope {
            BundleScope::Full => "full",
            BundleScope::Related => "related",
        };
        let request_hash = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(
                    "specspace-ai-export-request-v1",
                    request.proposal_id,
                    request.expected_head_sha.as_str(),
                    scope,
                    &related,
                    &request.coverage_index,
                ))
                .map_err(|_| BundleExportError::Invalid)?,
            )
        );
        let mut tx = self.pool.begin().await.map_err(|error| {
            eprintln!("bundle sql error: {error}");
            BundleExportError::Unavailable
        })?;
        let access: Option<ExportScope> = sqlx::query_as(
            "SELECT p.organization_id,p.repository_id,m.role,p.state,p.branch,p.base_sha,p.head_sha,g.policy_version,g.external_ai_export_enabled FROM proposals p JOIN organizations g ON g.id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id JOIN users u ON u.id=m.user_id WHERE p.id=$1 AND m.user_id=$2 AND u.status='ACTIVE' AND (p.owner_id=$2 OR p.author_id=$2 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$2 AND c.access='EDIT')) FOR UPDATE OF p,g",
        )
        .bind(request.proposal_id)
        .bind(request.actor_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| BundleExportError::Unavailable)?;
        let Some(ExportScope {
            organization_id: org,
            repository_id: _,
            role,
            state,
            branch,
            base_sha: base,
            head_sha: head,
            policy_version: policy,
            external_ai_export_enabled,
        }) = access
        else {
            return Err(BundleExportError::NotFound);
        };
        if !external_ai_export_enabled {
            return Err(BundleExportError::PolicyDisabled);
        }
        if role == "READER" {
            return Err(BundleExportError::Forbidden);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!(
                "ai-bundle-export:{org}:{}:{}",
                request.actor_id,
                key.as_str()
            ))
            .execute(&mut *tx)
            .await
            .map_err(|error| {
                eprintln!("bundle sql error: {error}");
                BundleExportError::Unavailable
            })?;
        let old: Option<Existing> = sqlx::query_as("SELECT id,job_id,request_hash,status FROM export_bundles WHERE organization_id=$1 AND actor_id=$2 AND idempotency_key=$3")
            .bind(org).bind(request.actor_id).bind(key.as_str()).fetch_optional(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        if let Some(old) = old {
            if old.request_hash != request_hash || old.status == "REVOKED" {
                return Err(BundleExportError::IdempotencyMismatch);
            }
            tx.commit().await.map_err(|error| {
                eprintln!("bundle sql error: {error}");
                BundleExportError::Unavailable
            })?;
            return Ok(BundleExportTicket {
                bundle_id: old.id,
                proposal_id: request.proposal_id,
                job_id: old.job_id,
                state: old.status,
                replayed: true,
            });
        }
        if !matches!(
            state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
        ) || head.as_deref() != Some(request.expected_head_sha.as_str())
            || base.as_deref().is_none_or(|sha| !valid_sha(sha))
            || branch.len() < 8
        {
            return Err(BundleExportError::Stale);
        }
        let base = base.expect("validated base SHA");
        let mut proposal_context: serde_json::Value = sqlx::query_scalar(PROPOSAL_CONTEXT_SQL)
            .bind(org)
            .bind(request.proposal_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        if let Some(index) = &request.coverage_index {
            proposal_context["coverage_index_markdown"] = serde_json::Value::String(
                index.render(request.proposal_id, &request.expected_head_sha),
            );
        }
        let bundle = Uuid::new_v4();
        let job = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO jobs(id,organization_id,kind,payload,max_attempts) VALUES($1,$2,'EXPORT_BUNDLE',$3,8)")
            .bind(job).bind(org).bind(serde_json::json!({"bundle_id":bundle})).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'AI_BUNDLE_EXPORT_RESERVED',$4,$5,NULL,'PREPARING')")
            .bind(audit).bind(org).bind(request.actor_id).bind(request.proposal_id).bind(bundle.to_string()).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'AI_BUNDLE_EXPORT_RESERVED',$3,$4)")
            .bind(event).bind(org).bind(request.proposal_id).bind(serde_json::json!({"bundle_id":bundle,"job_id":job})).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO export_bundles(id,organization_id,proposal_id,actor_id,idempotency_key,request_hash,base_sha,export_head_sha,branch,scope,related_document_ids,policy_version,schema_version,instructions_version,job_id,audit_id,event_id,expires_at,proposal_context) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,clock_timestamp()+interval '7 days',$18)")
            .bind(bundle).bind(org).bind(request.proposal_id).bind(request.actor_id).bind(key.as_str()).bind(&request_hash).bind(base).bind(&request.expected_head_sha).bind(branch).bind(scope).bind(serde_json::to_value(&related).map_err(|_|BundleExportError::Invalid)?).bind(policy).bind(BUNDLE_SCHEMA_VERSION).bind(INSTRUCTIONS_VERSION).bind(job).bind(audit).bind(event).bind(proposal_context).execute(&mut *tx).await.map_err(|error| { eprintln!("bundle insert error: {error}"); BundleExportError::Unavailable })?;
        tx.commit().await.map_err(|error| {
            eprintln!("bundle sql error: {error}");
            BundleExportError::Unavailable
        })?;
        Ok(BundleExportTicket {
            bundle_id: bundle,
            proposal_id: request.proposal_id,
            job_id: job,
            state: "PREPARING".into(),
            replayed: false,
        })
    }

    pub async fn renew(
        &self,
        actor: Uuid,
        proposal: Uuid,
        source_bundle: Uuid,
        key: &IdempotencyKey,
    ) -> Result<BundleExportTicket, BundleExportError> {
        if actor.is_nil() || proposal.is_nil() || source_bundle.is_nil() {
            return Err(BundleExportError::Invalid);
        }
        let request_hash = format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&("specspace-ai-export-renew-v1", proposal, source_bundle))
                    .map_err(|_| BundleExportError::Invalid)?,
            )
        );
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        let source: Option<RenewalSource> = sqlx::query_as(
            "SELECT p.organization_id,m.role,p.state AS proposal_state,p.branch AS proposal_branch,g.policy_version,b.branch AS source_branch,b.base_sha AS source_base_sha,b.export_head_sha AS source_head_sha,b.scope,b.related_document_ids,b.policy_version AS source_policy_version,b.proposal_context,g.external_ai_export_enabled FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN organizations g ON g.id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE b.id=$3 AND b.proposal_id=$2 AND b.status='EXPIRED' AND b.expires_at<=clock_timestamp() AND b.manifest IS NOT NULL AND b.storage_key IS NULL AND u.status='ACTIVE' AND (p.owner_id=$1 OR p.author_id=$1 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$1 AND c.access='EDIT')) FOR UPDATE OF p,g",
        )
        .bind(actor)
        .bind(proposal)
        .bind(source_bundle)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| BundleExportError::Unavailable)?;
        let Some(source) = source else {
            return Err(BundleExportError::NotFound);
        };
        if !source.external_ai_export_enabled {
            return Err(BundleExportError::PolicyDisabled);
        }
        if source.role == "READER" {
            return Err(BundleExportError::Forbidden);
        }
        if !matches!(
            source.proposal_state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
        ) || source.proposal_branch != source.source_branch
            || source.policy_version != source.source_policy_version
            || !valid_sha(&source.source_base_sha)
            || !valid_sha(&source.source_head_sha)
        {
            return Err(BundleExportError::Stale);
        }
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!(
                "ai-bundle-export:{}:{}:{}",
                source.organization_id,
                actor,
                key.as_str()
            ))
            .execute(&mut *tx)
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        let old: Option<Existing> = sqlx::query_as("SELECT id,job_id,request_hash,status FROM export_bundles WHERE organization_id=$1 AND actor_id=$2 AND idempotency_key=$3")
            .bind(source.organization_id).bind(actor).bind(key.as_str()).fetch_optional(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        if let Some(old) = old {
            if old.request_hash != request_hash || old.status == "REVOKED" {
                return Err(BundleExportError::IdempotencyMismatch);
            }
            tx.commit()
                .await
                .map_err(|_| BundleExportError::Unavailable)?;
            return Ok(BundleExportTicket {
                bundle_id: old.id,
                proposal_id: proposal,
                job_id: old.job_id,
                state: old.status,
                replayed: true,
            });
        }
        let bundle = Uuid::new_v4();
        let job = Uuid::new_v4();
        let audit = Uuid::new_v4();
        let event = Uuid::new_v4();
        sqlx::query("INSERT INTO jobs(id,organization_id,kind,payload,max_attempts) VALUES($1,$2,'EXPORT_BUNDLE',$3,8)")
            .bind(job).bind(source.organization_id).bind(serde_json::json!({"bundle_id":bundle})).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,operation_id,result) VALUES($1,$2,$3,'AI_BUNDLE_EXPORT_RESERVED',$4,$5,NULL,'PREPARING')")
            .bind(audit).bind(source.organization_id).bind(actor).bind(proposal).bind(bundle.to_string()).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'AI_BUNDLE_EXPORT_RESERVED',$3,$4)")
            .bind(event).bind(source.organization_id).bind(proposal).bind(serde_json::json!({"bundle_id":bundle,"job_id":job,"renewed_from":source_bundle})).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO export_bundles(id,organization_id,proposal_id,actor_id,idempotency_key,request_hash,base_sha,export_head_sha,branch,scope,related_document_ids,policy_version,schema_version,instructions_version,job_id,audit_id,event_id,expires_at,proposal_context,renewal_of) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,clock_timestamp()+interval '7 days',$18,$19)")
            .bind(bundle).bind(source.organization_id).bind(proposal).bind(actor).bind(key.as_str()).bind(&request_hash).bind(&source.source_base_sha).bind(&source.source_head_sha).bind(&source.source_branch).bind(&source.scope).bind(&source.related_document_ids).bind(source.source_policy_version).bind(BUNDLE_SCHEMA_VERSION).bind(INSTRUCTIONS_VERSION).bind(job).bind(audit).bind(event).bind(&source.proposal_context).bind(source_bundle).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        tx.commit()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        Ok(BundleExportTicket {
            bundle_id: bundle,
            proposal_id: proposal,
            job_id: job,
            state: "PREPARING".into(),
            replayed: false,
        })
    }

    pub async fn preview_export(
        &self,
        request: &BundleExportRequest,
    ) -> Result<BundleExportLease, BundleExportError> {
        if request.proposal_id.is_nil()
            || request.actor_id.is_nil()
            || !valid_sha(&request.expected_head_sha)
            || request.related_document_ids.len() > 1000
            || request.coverage_index.as_ref().is_some_and(|index| {
                request.scope != BundleScope::Related
                    || !index.validate_for_group(&request.related_document_ids)
            })
            || (request.scope == BundleScope::Full && !request.related_document_ids.is_empty())
            || (request.scope == BundleScope::Related && request.related_document_ids.is_empty())
        {
            return Err(BundleExportError::Invalid);
        }
        let mut related = request.related_document_ids.clone();
        related.sort_by_key(|value| value.to_lowercase());
        if related
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 200 || id.chars().any(char::is_control))
            || related
                .windows(2)
                .any(|pair| pair[0].eq_ignore_ascii_case(&pair[1]))
        {
            return Err(BundleExportError::Invalid);
        }
        let access: Option<ExportScope> = sqlx::query_as(
            "SELECT p.organization_id,p.repository_id,m.role,p.state,p.branch,p.base_sha,p.head_sha,g.policy_version,g.external_ai_export_enabled FROM proposals p JOIN organizations g ON g.id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id JOIN users u ON u.id=m.user_id WHERE p.id=$1 AND m.user_id=$2 AND u.status='ACTIVE' AND (p.owner_id=$2 OR p.author_id=$2 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$2 AND c.access='EDIT'))",
        )
        .bind(request.proposal_id)
        .bind(request.actor_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| BundleExportError::Unavailable)?;
        let Some(ExportScope {
            organization_id,
            repository_id,
            role,
            state,
            branch,
            base_sha,
            head_sha,
            policy_version,
            external_ai_export_enabled,
        }) = access
        else {
            return Err(BundleExportError::NotFound);
        };
        if !external_ai_export_enabled {
            return Err(BundleExportError::PolicyDisabled);
        }
        if role == "READER" {
            return Err(BundleExportError::Forbidden);
        }
        let base_sha = base_sha.ok_or(BundleExportError::Stale)?;
        if !matches!(
            state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED"
        ) || head_sha.as_deref() != Some(request.expected_head_sha.as_str())
            || !valid_sha(&base_sha)
        {
            return Err(BundleExportError::Stale);
        }
        let mut proposal_context: serde_json::Value = sqlx::query_scalar(PROPOSAL_CONTEXT_SQL)
            .bind(organization_id)
            .bind(request.proposal_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        if let Some(index) = &request.coverage_index {
            proposal_context["coverage_index_markdown"] = serde_json::Value::String(
                index.render(request.proposal_id, &request.expected_head_sha),
            );
        }
        Ok(BundleExportLease {
            bundle_id: Uuid::new_v4(),
            job_id: Uuid::new_v4(),
            organization_id,
            proposal_id: request.proposal_id,
            repository_id,
            actor_id: request.actor_id,
            branch,
            base_sha,
            head_sha: request.expected_head_sha.clone(),
            scope: request.scope,
            related_document_ids: related,
            policy_version,
            proposal_context,
            renewal_of: None,
            worker: Uuid::new_v4(),
            attempt: 1,
        })
    }

    pub async fn import_bundle(
        &self,
        actor: Uuid,
        proposal: Uuid,
        bundle: Uuid,
    ) -> Result<Option<ImportBundleRecord>, BundleExportError> {
        sqlx::query_as::<_, ImportBundleRecord>("SELECT b.id AS bundle_id,b.organization_id,b.proposal_id,p.repository_id,b.actor_id,b.branch,b.base_sha,b.export_head_sha,b.policy_version,b.manifest,b.storage_key FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN organizations o ON o.id=b.organization_id AND o.external_ai_export_enabled AND o.policy_version=b.policy_version JOIN memberships m ON m.organization_id=b.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE b.id=$3 AND b.proposal_id=$2 AND b.status='READY' AND b.expires_at>clock_timestamp() AND p.branch=b.branch AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND u.status='ACTIVE' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND (p.owner_id=$1 OR p.author_id=$1 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$1 AND c.access='EDIT'))")
            .bind(actor).bind(proposal).bind(bundle).fetch_optional(&self.pool).await.map_err(|_| BundleExportError::Unavailable)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stage_import(
        &self,
        actor: Uuid,
        proposal: Uuid,
        bundle: Uuid,
        predecessor: Option<Uuid>,
        result_sha: &str,
        object_key: &str,
        expected_head: &str,
        findings: serde_json::Value,
    ) -> Result<(Uuid, bool), BundleExportError> {
        if result_sha.len() != 64
            || !result_sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || findings.as_array().is_none()
        {
            return Err(BundleExportError::Invalid);
        }
        let record = self
            .import_bundle(actor, proposal, bundle)
            .await?
            .ok_or(BundleExportError::NotFound)?;
        if record.export_head_sha != expected_head {
            return Err(BundleExportError::Stale);
        }
        let id = Uuid::new_v4();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        let applied:Option<Uuid>=sqlx::query_scalar("SELECT id FROM ai_import_sessions WHERE organization_id=$1 AND bundle_id=$2 AND result_sha256=$3 AND state='APPLIED' LIMIT 1")
            .bind(record.organization_id).bind(bundle).bind(result_sha).fetch_optional(&mut *tx).await.map_err(|_|BundleExportError::Unavailable)?;
        if let Some(existing) = applied {
            tx.commit()
                .await
                .map_err(|_| BundleExportError::Unavailable)?;
            return Ok((existing, true));
        }
        let previous:Option<Uuid>=sqlx::query_scalar("SELECT id FROM ai_import_sessions WHERE organization_id=$1 AND bundle_id=$2 AND actor_id=$3 AND result_sha256<>$4 ORDER BY created_at DESC LIMIT 1")
            .bind(record.organization_id).bind(bundle).bind(actor).bind(result_sha).fetch_optional(&mut *tx).await.map_err(|_|BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO ai_import_sessions(id,organization_id,proposal_id,bundle_id,actor_id,predecessor_id,result_sha256,object_key,export_head_sha,state,findings,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'READY',$10,clock_timestamp()+interval '24 hours')")
            .bind(id).bind(record.organization_id).bind(proposal).bind(bundle).bind(actor).bind(predecessor.or(previous)).bind(result_sha).bind(object_key).bind(expected_head).bind(findings).execute(&mut *tx).await.map_err(|error| { eprintln!("import sql error: {error}"); BundleExportError::Unavailable })?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,result) VALUES($1,$2,$3,'AI_IMPORT_STAGED',$4,$5,'READY')")
            .bind(Uuid::new_v4()).bind(record.organization_id).bind(actor).bind(proposal).bind(id.to_string()).execute(&mut *tx).await.map_err(|_|BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'AI_IMPORT_STAGED',$3,$4)")
            .bind(Uuid::new_v4()).bind(record.organization_id).bind(proposal).bind(serde_json::json!({"import_session_id":id,"bundle_id":bundle,"result_sha256":result_sha})).execute(&mut *tx).await.map_err(|_|BundleExportError::Unavailable)?;
        tx.commit()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        Ok((id, false))
    }

    pub async fn import_session(
        &self,
        actor: Uuid,
        proposal: Uuid,
        session: Uuid,
    ) -> Result<Option<ImportSessionRecord>, BundleExportError> {
        sqlx::query_as::<_, ImportSessionRecord>("SELECT s.id,s.organization_id,s.proposal_id,s.bundle_id,s.actor_id,s.result_sha256,s.object_key,s.export_head_sha,s.state,s.preview_digest,s.expires_at::text,s.findings,b.branch,p.repository_id FROM ai_import_sessions s JOIN proposals p ON p.id=s.proposal_id AND p.organization_id=s.organization_id JOIN export_bundles b ON b.id=s.bundle_id AND b.organization_id=s.organization_id JOIN organizations o ON o.id=s.organization_id JOIN memberships m ON m.organization_id=s.organization_id AND m.user_id=$1 JOIN users u ON u.id=m.user_id WHERE s.id=$3 AND s.proposal_id=$2 AND s.expires_at>clock_timestamp() AND u.status='ACTIVE' AND b.status='READY' AND b.expires_at>clock_timestamp() AND o.external_ai_export_enabled AND o.policy_version=b.policy_version AND p.branch=b.branch AND p.base_sha=b.base_sha AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND (s.actor_id=$1 OR p.owner_id=$1 OR p.author_id=$1 OR m.role IN ('MAINTAINER','ADMIN') OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=s.organization_id AND c.proposal_id=p.id AND c.user_id=$1 AND c.access='EDIT'))")
            .bind(actor).bind(proposal).bind(session).fetch_optional(&self.pool).await.map_err(|_|BundleExportError::Unavailable)
    }

    pub async fn set_preview(
        &self,
        session: Uuid,
        actor: Uuid,
        digest: &str,
        findings: serde_json::Value,
    ) -> Result<(), BundleExportError> {
        let result=sqlx::query("UPDATE ai_import_sessions SET preview_digest=$3,findings=$4 WHERE id=$1 AND actor_id=$2 AND state='READY' AND expires_at>clock_timestamp()")
            .bind(session).bind(actor).bind(digest).bind(findings).execute(&self.pool).await.map_err(|_|BundleExportError::Unavailable)?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(BundleExportError::Stale)
        }
    }

    pub async fn mark_import_applied(
        &self,
        session: Uuid,
        actor: Uuid,
        digest: &str,
        head: &str,
    ) -> Result<bool, BundleExportError> {
        let result=sqlx::query("UPDATE ai_import_sessions SET state='APPLIED',applied_head_sha=$4 WHERE id=$1 AND actor_id=$2 AND state='READY' AND preview_digest=$3 AND expires_at>clock_timestamp()")
            .bind(session).bind(actor).bind(digest).bind(head).execute(&self.pool).await.map_err(|_|BundleExportError::Unavailable)?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn expired_import_objects(
        &self,
        limit: i64,
    ) -> Result<Vec<(Uuid, String)>, BundleExportError> {
        if !(1..=500).contains(&limit) {
            return Err(BundleExportError::Invalid);
        }
        sqlx::query_as("SELECT id,object_key FROM ai_import_sessions WHERE state='READY' AND expires_at<=clock_timestamp() ORDER BY expires_at,id LIMIT $1").bind(limit).fetch_all(&self.pool).await.map_err(|_|BundleExportError::Unavailable)
    }
    pub async fn expire_import(&self, id: Uuid, key: &str) -> Result<(), BundleExportError> {
        sqlx::query("UPDATE ai_import_sessions SET state='EXPIRED' WHERE id=$1 AND object_key=$2 AND state='READY' AND expires_at<=clock_timestamp()").bind(id).bind(key).execute(&self.pool).await.map_err(|_|BundleExportError::Unavailable)?;
        Ok(())
    }

    pub async fn expired_export_objects(
        &self,
        limit: i64,
    ) -> Result<Vec<(Uuid, String)>, BundleExportError> {
        if !(1..=500).contains(&limit) {
            return Err(BundleExportError::Invalid);
        }
        sqlx::query_as("SELECT id,storage_key FROM export_bundles WHERE status='READY' AND expires_at<=clock_timestamp() AND storage_key IS NOT NULL ORDER BY expires_at,id LIMIT $1")
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| BundleExportError::Unavailable)
    }

    pub async fn expire_export(&self, id: Uuid, key: &str) -> Result<bool, BundleExportError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        let expired: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "UPDATE export_bundles SET status='EXPIRED',storage_key=NULL WHERE id=$1 AND status='READY' AND expires_at<=clock_timestamp() AND storage_key=$2 RETURNING organization_id,proposal_id,actor_id",
        )
        .bind(id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| BundleExportError::Unavailable)?;
        let Some((organization, proposal, actor)) = expired else {
            tx.commit()
                .await
                .map_err(|_| BundleExportError::Unavailable)?;
            return Ok(false);
        };
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,after_ref,result) VALUES($1,$2,$3,'AI_BUNDLE_EXPORT_EXPIRED',$4,$5,'ARCHIVE_DELETED')")
            .bind(Uuid::new_v4()).bind(organization).bind(actor).bind(proposal).bind(id.to_string())
            .execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'AI_BUNDLE_EXPORT_EXPIRED',$3,$4)")
            .bind(Uuid::new_v4()).bind(organization).bind(proposal).bind(serde_json::json!({"bundle_id":id,"state":"EXPIRED"}))
            .execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
        tx.commit()
            .await
            .map_err(|_| BundleExportError::Unavailable)?;
        Ok(true)
    }
}

#[derive(Clone, Debug, FromRow)]
pub struct ImportBundleRecord {
    pub bundle_id: Uuid,
    pub organization_id: Uuid,
    pub proposal_id: Uuid,
    pub repository_id: Uuid,
    pub actor_id: Uuid,
    pub branch: String,
    pub base_sha: String,
    pub export_head_sha: String,
    pub policy_version: i64,
    pub manifest: serde_json::Value,
    pub storage_key: String,
}
#[derive(Clone, Debug, FromRow)]
pub struct ImportSessionRecord {
    pub id: Uuid,
    pub organization_id: Uuid,
    pub proposal_id: Uuid,
    pub bundle_id: Uuid,
    pub actor_id: Uuid,
    pub result_sha256: String,
    pub object_key: String,
    pub export_head_sha: String,
    pub state: String,
    pub preview_digest: Option<String>,
    pub expires_at: String,
    pub findings: serde_json::Value,
    pub branch: String,
    pub repository_id: Uuid,
}

fn valid_sha(value: &str) -> bool {
    (40..=128).contains(&value.len())
        && value.len().is_multiple_of(2)
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Debug, PartialEq, Eq)]
pub enum BundleLeaseError {
    Unavailable,
    LeaseLost,
    Invalid,
}

#[derive(Clone, Debug)]
pub struct BundleExportLease {
    pub bundle_id: Uuid,
    pub job_id: Uuid,
    pub organization_id: Uuid,
    pub proposal_id: Uuid,
    pub repository_id: Uuid,
    pub actor_id: Uuid,
    pub branch: String,
    pub base_sha: String,
    pub head_sha: String,
    pub scope: BundleScope,
    pub related_document_ids: Vec<String>,
    pub policy_version: i64,
    pub proposal_context: serde_json::Value,
    pub renewal_of: Option<Uuid>,
    pub worker: Uuid,
    pub attempt: i32,
}

#[derive(Clone, Debug)]
pub struct BundleExportResult {
    pub manifest: serde_json::Value,
    pub manifest_hash: String,
    pub storage_key: String,
    pub archive_bytes: i64,
    pub file_count: i32,
    pub character_count: i64,
}

impl PgAiBundles {
    pub async fn claim(&self, worker: Uuid) -> Result<Option<BundleExportLease>, BundleLeaseError> {
        if worker.is_nil() {
            return Err(BundleLeaseError::Invalid);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        let row: Option<(Uuid, Uuid, i32)> = sqlx::query_as(
            "WITH candidate AS (SELECT j.id FROM jobs j JOIN export_bundles b ON b.job_id=j.id WHERE j.kind='EXPORT_BUNDLE' AND b.status='PREPARING' AND j.available_at<=clock_timestamp() AND (j.state='QUEUED' OR (j.state='RUNNING' AND j.leased_until<=clock_timestamp())) AND j.attempts<j.max_attempts ORDER BY j.created_at,j.id FOR UPDATE OF j SKIP LOCKED LIMIT 1) UPDATE jobs j SET state='RUNNING',lease_owner=$1,attempts=j.attempts+1,leased_until=clock_timestamp()+interval '60 seconds',heartbeat_at=clock_timestamp() FROM candidate c WHERE j.id=c.id RETURNING j.id,j.organization_id,j.attempts"
        ).bind(worker).fetch_optional(&mut *tx).await.map_err(|_| BundleLeaseError::Unavailable)?;
        let Some((job_id, org, attempt)) = row else {
            tx.commit()
                .await
                .map_err(|_| BundleLeaseError::Unavailable)?;
            return Ok(None);
        };
        let lease = sqlx::query_as::<_, LeaseRow>(
            "SELECT b.id AS bundle_id,b.proposal_id,p.repository_id,b.actor_id,b.branch,b.base_sha,b.export_head_sha AS head_sha,b.scope,b.related_document_ids,b.policy_version,b.proposal_context,b.renewal_of FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id WHERE b.job_id=$1 AND b.organization_id=$2 AND b.status='PREPARING'"
        ).bind(job_id).bind(org).fetch_one(&mut *tx).await.map_err(|_| BundleLeaseError::Unavailable)?;
        tx.commit()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        Ok(Some(BundleExportLease {
            bundle_id: lease.bundle_id,
            job_id,
            organization_id: org,
            proposal_id: lease.proposal_id,
            repository_id: lease.repository_id,
            actor_id: lease.actor_id,
            branch: lease.branch,
            base_sha: lease.base_sha,
            head_sha: lease.head_sha,
            scope: if lease.scope == "full" {
                BundleScope::Full
            } else {
                BundleScope::Related
            },
            related_document_ids: serde_json::from_value(lease.related_document_ids)
                .map_err(|_| BundleLeaseError::Invalid)?,
            policy_version: lease.policy_version,
            proposal_context: lease.proposal_context,
            renewal_of: lease.renewal_of,
            worker,
            attempt,
        }))
    }

    pub async fn authorize(&self, lease: &BundleExportLease) -> Result<bool, BundleLeaseError> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN organizations o ON o.id=b.organization_id JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id JOIN memberships m ON m.organization_id=b.organization_id AND m.user_id=b.actor_id JOIN users u ON u.id=m.user_id WHERE b.id=$1 AND b.status='PREPARING' AND p.repository_id=$2 AND p.branch=b.branch AND (b.renewal_of IS NOT NULL OR (p.base_sha=b.base_sha AND p.head_sha=b.export_head_sha)) AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND o.external_ai_export_enabled AND o.policy_version=b.policy_version AND r.provider='GITHUB' AND r.default_branch='main' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE' AND (p.owner_id=b.actor_id OR p.author_id=b.actor_id OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=b.organization_id AND c.proposal_id=p.id AND c.user_id=b.actor_id AND c.access='EDIT')) AND EXISTS(SELECT 1 FROM jobs j WHERE j.id=b.job_id AND j.state='RUNNING' AND j.lease_owner=$3 AND j.attempts=$4 AND j.leased_until>clock_timestamp()))")
            .bind(lease.bundle_id).bind(lease.repository_id).bind(lease.worker).bind(lease.attempt).fetch_one(&self.pool).await.map_err(|_| BundleLeaseError::Unavailable)
    }

    pub async fn heartbeat(&self, lease: &BundleExportLease) -> Result<(), BundleLeaseError> {
        let changed=sqlx::query("UPDATE jobs SET leased_until=clock_timestamp()+interval '60 seconds',heartbeat_at=clock_timestamp() WHERE id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$3 AND leased_until>clock_timestamp() AND kind='EXPORT_BUNDLE'").bind(lease.job_id).bind(lease.worker).bind(lease.attempt).execute(&self.pool).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
        if changed == 1 {
            Ok(())
        } else {
            Err(BundleLeaseError::LeaseLost)
        }
    }

    pub async fn complete(
        &self,
        lease: &BundleExportLease,
        result: BundleExportResult,
    ) -> Result<(), BundleLeaseError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        let changed=sqlx::query("UPDATE export_bundles SET status='READY',manifest=$3,manifest_hash=$4,storage_key=$5,completed_at=clock_timestamp(),file_count=$6,archive_bytes=$7,character_count=$8,fence_worker=$9,fence_attempt=$10 WHERE id=$1 AND job_id=$2 AND status='PREPARING' AND EXISTS(SELECT 1 FROM jobs j JOIN proposals p ON p.id=export_bundles.proposal_id AND p.organization_id=export_bundles.organization_id JOIN organizations o ON o.id=export_bundles.organization_id WHERE j.id=export_bundles.job_id AND j.state='RUNNING' AND j.lease_owner=$9 AND j.attempts=$10 AND j.leased_until>clock_timestamp() AND p.branch=export_bundles.branch AND (export_bundles.renewal_of IS NOT NULL OR (p.base_sha=export_bundles.base_sha AND p.head_sha=export_bundles.export_head_sha)) AND o.external_ai_export_enabled AND o.policy_version=export_bundles.policy_version)")
            .bind(lease.bundle_id).bind(lease.job_id).bind(result.manifest).bind(result.manifest_hash).bind(result.storage_key).bind(result.file_count).bind(result.archive_bytes).bind(result.character_count).bind(lease.worker).bind(lease.attempt).execute(&mut *tx).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
        if changed != 1 {
            return Err(BundleLeaseError::LeaseLost);
        }
        let job=sqlx::query("UPDATE jobs SET state='SUCCEEDED',result=$3,lease_owner=NULL,leased_until=NULL WHERE id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$4 AND leased_until>clock_timestamp() AND kind='EXPORT_BUNDLE'")
            .bind(lease.job_id).bind(lease.worker).bind(serde_json::json!({"bundle_id":lease.bundle_id,"state":"READY"})).bind(lease.attempt).execute(&mut *tx).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
        if job != 1 {
            return Err(BundleLeaseError::LeaseLost);
        }
        tx.commit()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        Ok(())
    }

    pub async fn fail(
        &self,
        lease: &BundleExportLease,
        code: &str,
        retryable: bool,
        context_invalid: bool,
    ) -> Result<(), BundleLeaseError> {
        if !code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || code.len() > 64
        {
            return Err(BundleLeaseError::Invalid);
        }
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        let retry = retryable && !context_invalid && lease.attempt < 8;
        if retry {
            let changed=sqlx::query("UPDATE jobs SET state='QUEUED',available_at=clock_timestamp()+make_interval(secs=>$3),lease_owner=NULL,leased_until=NULL WHERE id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$4 AND leased_until>clock_timestamp() AND kind='EXPORT_BUNDLE' AND EXISTS(SELECT 1 FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id JOIN organizations o ON o.id=b.organization_id WHERE b.job_id=jobs.id AND b.status='PREPARING' AND p.branch=b.branch AND (b.renewal_of IS NOT NULL OR (p.base_sha=b.base_sha AND p.head_sha=b.export_head_sha)) AND o.policy_version=b.policy_version)").bind(lease.job_id).bind(lease.worker).bind((2_i64.pow(lease.attempt.min(8) as u32)).min(300) as f64).bind(lease.attempt).execute(&mut *tx).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
            if changed != 1 {
                return Err(BundleLeaseError::LeaseLost);
            }
        } else {
            let terminal = if context_invalid { "REVOKED" } else { "FAILED" };
            let changed=sqlx::query("UPDATE export_bundles SET status=$6,error_code=$3,fence_worker=$4,fence_attempt=$5 WHERE id=$1 AND job_id=$2 AND status='PREPARING' AND EXISTS(SELECT 1 FROM jobs j WHERE j.id=export_bundles.job_id AND j.state='RUNNING' AND j.lease_owner=$4 AND j.attempts=$5 AND j.leased_until>clock_timestamp()) AND ($6='REVOKED' OR EXISTS(SELECT 1 FROM proposals p JOIN organizations o ON o.id=export_bundles.organization_id WHERE p.id=export_bundles.proposal_id AND p.organization_id=export_bundles.organization_id AND p.branch=export_bundles.branch AND (export_bundles.renewal_of IS NOT NULL OR (p.base_sha=export_bundles.base_sha AND p.head_sha=export_bundles.export_head_sha)) AND o.policy_version=export_bundles.policy_version))").bind(lease.bundle_id).bind(lease.job_id).bind(code).bind(lease.worker).bind(lease.attempt).bind(terminal).execute(&mut *tx).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
            if changed != 1 {
                return Err(BundleLeaseError::LeaseLost);
            }
            let job_state = if context_invalid {
                "CANCELLED"
            } else {
                "FAILED"
            };
            let changed=sqlx::query("UPDATE jobs SET state=$5,result=$3,lease_owner=NULL,leased_until=NULL WHERE id=$1 AND state='RUNNING' AND lease_owner=$2 AND attempts=$4 AND leased_until>clock_timestamp() AND kind='EXPORT_BUNDLE'").bind(lease.job_id).bind(lease.worker).bind(serde_json::json!({"bundle_id":lease.bundle_id,"error_code":code})).bind(lease.attempt).bind(job_state).execute(&mut *tx).await.map_err(|_|BundleLeaseError::Unavailable)?.rows_affected();
            if changed != 1 {
                return Err(BundleLeaseError::LeaseLost);
            }
        }
        tx.commit()
            .await
            .map_err(|_| BundleLeaseError::Unavailable)?;
        Ok(())
    }
}

#[derive(FromRow)]
struct LeaseRow {
    bundle_id: Uuid,
    proposal_id: Uuid,
    repository_id: Uuid,
    actor_id: Uuid,
    branch: String,
    base_sha: String,
    head_sha: String,
    scope: String,
    related_document_ids: serde_json::Value,
    policy_version: i64,
    proposal_context: serde_json::Value,
    renewal_of: Option<Uuid>,
}
