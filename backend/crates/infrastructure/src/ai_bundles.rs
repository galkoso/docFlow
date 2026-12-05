//! Durable admission for proposal-scoped AI bundle exports.
//! Git and object storage work must happen only after this reservation commits.
use serde::Serialize;
use sha2::{Digest, Sha256};
use specspace_application::{ai_bundle::BundleScope, proposal::IdempotencyKey};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum BundleExportError {
    Invalid,
    NotFound,
    Forbidden,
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
    role: String,
    state: String,
    branch: String,
    base_sha: Option<String>,
    head_sha: Option<String>,
    policy_version: i64,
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
                ))
                .map_err(|_| BundleExportError::Invalid)?,
            )
        );
        let mut tx = self.pool.begin().await.map_err(|error| {
            eprintln!("bundle sql error: {error}");
            BundleExportError::Unavailable
        })?;
        let access: Option<ExportScope> = sqlx::query_as(
            "SELECT p.organization_id,m.role,p.state,p.branch,p.base_sha,p.head_sha,g.policy_version FROM proposals p JOIN organizations g ON g.id=p.organization_id JOIN memberships m ON m.organization_id=p.organization_id JOIN users u ON u.id=m.user_id WHERE p.id=$1 AND m.user_id=$2 AND u.status='ACTIVE' AND (p.owner_id=$2 OR p.author_id=$2 OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=$2 AND c.access='EDIT')) FOR UPDATE OF p",
        )
        .bind(request.proposal_id)
        .bind(request.actor_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| BundleExportError::Unavailable)?;
        let Some(ExportScope {
            organization_id: org,
            role,
            state,
            branch,
            base_sha: base,
            head_sha: head,
            policy_version: policy,
        }) = access
        else {
            return Err(BundleExportError::NotFound);
        };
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
        sqlx::query("INSERT INTO export_bundles(id,organization_id,proposal_id,actor_id,idempotency_key,request_hash,base_sha,export_head_sha,branch,scope,related_document_ids,policy_version,schema_version,instructions_version,job_id,audit_id,event_id,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,'1.0','1.0',$13,$14,$15,clock_timestamp()+interval '7 days')")
            .bind(bundle).bind(org).bind(request.proposal_id).bind(request.actor_id).bind(key.as_str()).bind(&request_hash).bind(base).bind(&request.expected_head_sha).bind(branch).bind(scope).bind(serde_json::to_value(&related).map_err(|_|BundleExportError::Invalid)?).bind(policy).bind(job).bind(audit).bind(event).execute(&mut *tx).await.map_err(|_| BundleExportError::Unavailable)?;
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
}

fn valid_sha(value: &str) -> bool {
    (40..=128).contains(&value.len())
        && value.len().is_multiple_of(2)
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
