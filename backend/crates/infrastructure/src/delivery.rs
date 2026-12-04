//! Durable delivery-status decisions, separate from proposal merge state.
use specspace_application::comparison_reader::RepositoryBinding;
use specspace_application::delivery::{
    DeliveryDecision, DeliveryEvidence, DeliveryStatus, DeliveryTransitionRequest,
    DeliveryTransitionResult, assess_delivery_transition,
};
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryError {
    Invalid(&'static str),
    NotFound,
    Forbidden,
    Stale,
    StateChanged,
    Conflict,
    Unavailable,
}
impl From<sqlx::Error> for DeliveryError {
    fn from(error: sqlx::Error) -> Self {
        match error.as_database_error().and_then(|e| e.constraint()) {
            Some("proposal_delivery_actions_organization_id_request_id_key") => Self::Conflict,
            _ => Self::Unavailable,
        }
    }
}

#[derive(FromRow)]
struct Current {
    organization: Uuid,
    repository: Uuid,
    remote_id: String,
    installation_id: String,
    ref_configuration_version: i64,
    author: Uuid,
    role: String,
    domains: Vec<String>,
    state: String,
    status: String,
    version: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeliveryProviderContext {
    pub repository: Uuid,
    pub organization: Uuid,
    pub remote_id: String,
    pub installation_id: String,
    pub ref_configuration_version: i64,
    pub pull_request_number: u64,
    pub evidence_reference: String,
    pub development_repository: Option<RepositoryBinding>,
    pub development_repository_full_name: String,
}

#[derive(FromRow)]
struct Replay {
    actor_id: Uuid,
    request_hash: String,
    from_status: String,
    to_status: String,
    resulting_version: i64,
    evidence_reference: Option<String>,
}

pub struct PgDelivery {
    pool: PgPool,
}
impl PgDelivery {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Checks membership, domain and proposal version before external provider
    /// reads. The same context is compared again when the status transaction
    /// commits, fencing configuration edits during network I/O.
    pub async fn implementation_context(
        &self,
        actor: Uuid,
        proposal: Uuid,
        mut request: DeliveryTransitionRequest,
    ) -> Result<DeliveryProviderContext, DeliveryError> {
        if actor.is_nil() || proposal.is_nil() {
            return Err(DeliveryError::Invalid("INVALID_DELIVERY_TRANSITION"));
        }
        request.normalize().map_err(DeliveryError::Invalid)?;
        if request.status != DeliveryStatus::Implemented {
            return Err(DeliveryError::Invalid("INVALID_DELIVERY_TRANSITION"));
        }
        let mut tx = self.transaction().await?;
        let current = self.current(&mut tx, actor, proposal).await?;
        authorize_implementation(actor, &current, request.expected_version)?;
        let context = DeliveryProviderContext {
            repository: current.repository,
            organization: current.organization,
            remote_id: current.remote_id,
            installation_id: current.installation_id,
            ref_configuration_version: current.ref_configuration_version,
            pull_request_number: request
                .development_pull_request_number()
                .ok_or(DeliveryError::Invalid("DEVELOPMENT_PULL_REQUEST_REQUIRED"))?,
            evidence_reference: request
                .evidence_reference()
                .ok_or(DeliveryError::Invalid("DELIVERY_EVIDENCE_REQUIRED"))?
                .to_owned(),
            development_repository: None,
            development_repository_full_name: request
                .development_pull_request_repository()
                .map(|(owner, repository)| format!("{owner}/{repository}"))
                .ok_or(DeliveryError::Invalid("DEVELOPMENT_PULL_REQUEST_REQUIRED"))?,
        };
        tx.commit().await?;
        Ok(context)
    }

    /// Returns whether this request has already been committed for this actor.
    /// The transition method remains responsible for comparing the fingerprint.
    pub async fn request_exists(
        &self,
        actor: Uuid,
        proposal: Uuid,
        request_id: Uuid,
    ) -> Result<bool, DeliveryError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM proposal_delivery_actions WHERE proposal_id=$1 AND actor_id=$2 AND request_id=$3)",
        )
        .bind(proposal)
        .bind(actor)
        .bind(request_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    pub async fn transition(
        &self,
        actor: Uuid,
        proposal: Uuid,
        mut request: DeliveryTransitionRequest,
        verified_development_pr: Option<&DeliveryProviderContext>,
    ) -> Result<DeliveryTransitionResult, DeliveryError> {
        if actor.is_nil() || proposal.is_nil() {
            return Err(DeliveryError::Invalid("INVALID_DELIVERY_TRANSITION"));
        }
        request.normalize().map_err(DeliveryError::Invalid)?;
        let mut tx = self.transaction().await?;
        let current = self.current(&mut tx, actor, proposal).await?;
        let fingerprint = request.fingerprint(current.organization, proposal, actor);
        if let Some(replay) = sqlx::query_as::<_, Replay>(
            "SELECT actor_id,request_hash,from_status,to_status,resulting_version,evidence_reference FROM proposal_delivery_actions
             WHERE organization_id=$1 AND request_id=$2",
        )
        .bind(current.organization)
        .bind(request.request_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            if replay.actor_id != actor || replay.request_hash != fingerprint {
                return Err(DeliveryError::Conflict);
            }
            let status = DeliveryStatus::parse(&replay.to_status)
                .ok_or(DeliveryError::Unavailable)?;
            tx.commit().await?;
            return Ok(DeliveryTransitionResult {
                proposal_id: proposal,
                request_id: request.request_id,
                status,
                evidence_reference: replay.evidence_reference,
                version: replay.resulting_version,
                changed: replay.from_status != replay.to_status,
                replayed: true,
            });
        }
        if !matches!(
            current.state.as_str(),
            "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED" | "MERGED"
        ) {
            return Err(DeliveryError::StateChanged);
        }
        if current.version != request.expected_version || current.version == i64::MAX {
            return Err(DeliveryError::Stale);
        }
        let development_attestation = if next_is_implemented(request.status) {
            let context = verified_development_pr.ok_or(DeliveryError::Forbidden)?;
            authorize_implementation(actor, &current, request.expected_version)?;
            if context.repository != current.repository
                || context.remote_id != current.remote_id
                || context.installation_id != current.installation_id
                || context.ref_configuration_version != current.ref_configuration_version
                || Some(context.evidence_reference.as_str()) != request.evidence_reference()
                || Some(context.pull_request_number) != request.development_pull_request_number()
                || context
                    .development_repository
                    .as_ref()
                    .is_none_or(|binding| {
                        binding.repository.is_nil()
                            || binding.remote_id == 0
                            || binding.installation_id == 0
                    })
            {
                return Err(DeliveryError::Stale);
            }
            let binding = context
                .development_repository
                .as_ref()
                .expect("checked above");
            let registered = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM development_repositories r WHERE r.id=$1 AND r.organization_id=$2 AND r.provider='GITHUB' AND r.remote_id=$3 AND r.installation_id=$4 AND lower(r.github_full_name)=lower($5))",
            )
            .bind(binding.repository)
            .bind(current.organization)
            .bind(binding.remote_id.to_string())
            .bind(binding.installation_id.to_string())
            .bind(&context.development_repository_full_name)
            .fetch_one(&mut *tx)
            .await?;
            if !registered {
                return Err(DeliveryError::Stale);
            }
            true
        } else {
            if verified_development_pr.is_some() {
                return Err(DeliveryError::Invalid("INVALID_DELIVERY_TRANSITION"));
            }
            if current.author == actor
                || !matches!(current.role.as_str(), "REVIEWER" | "MAINTAINER" | "ADMIN")
            {
                return Err(DeliveryError::Forbidden);
            }
            false
        };
        let product_approval = current.domains.iter().any(|domain| domain == "PRODUCT");
        let next = request.status;
        let previous = DeliveryStatus::parse(&current.status).ok_or(DeliveryError::Unavailable)?;
        let evidence = DeliveryEvidence {
            merged_development_pr: development_attestation,
            release_reference: request.evidence_reference.is_some(),
            product_approval,
            planned_explicit: request.planned_explicit,
        };
        match assess_delivery_transition(previous, next, evidence) {
            DeliveryDecision::Allowed => {}
            DeliveryDecision::ProductApprovalRequired => return Err(DeliveryError::Forbidden),
            DeliveryDecision::PlannedMustBeExplicit => {
                return Err(DeliveryError::Invalid("PLANNED_MUST_BE_EXPLICIT"));
            }
            DeliveryDecision::MergedDevelopmentPrRequired => return Err(DeliveryError::Forbidden),
            DeliveryDecision::ReleaseEvidenceRequired => {
                return Err(DeliveryError::Invalid("DELIVERY_EVIDENCE_REQUIRED"));
            }
            DeliveryDecision::InvalidTransition => return Err(DeliveryError::Stale),
        }

        let changed = previous != next;
        let next_version = if changed {
            current.version + 1
        } else {
            current.version
        };
        let action_id = Uuid::new_v4();
        let audit_id = Uuid::new_v4();
        let event_id = Uuid::new_v4();
        let payload = serde_json::json!({
            "action_id": action_id,
            "from_status": previous.as_str(),
            "to_status": next.as_str(),
            "evidence_reference": request.evidence_reference,
            "resulting_version": next_version,
        });
        sqlx::query("INSERT INTO proposal_delivery_actions(id,organization_id,proposal_id,actor_id,request_id,request_hash,from_status,to_status,expected_version,resulting_version,evidence_reference,planned_explicit,audit_id,event_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(action_id).bind(current.organization).bind(proposal).bind(actor).bind(request.request_id).bind(&fingerprint)
            .bind(previous.as_str()).bind(next.as_str()).bind(current.version).bind(next_version)
            .bind(&request.evidence_reference).bind(request.planned_explicit).bind(audit_id).bind(event_id)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_events(id,organization_id,actor_id,action,entity_id,before_ref,after_ref,result) VALUES($1,$2,$3,'PROPOSAL_DELIVERY_CHANGED',$4,$5,$6,'ACCEPTED')")
            .bind(audit_id).bind(current.organization).bind(actor).bind(proposal).bind(previous.as_str()).bind(next.as_str()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO outbox(id,organization_id,event_type,entity_id,payload) VALUES($1,$2,'PROPOSAL_DELIVERY_CHANGED',$3,$4)")
            .bind(event_id).bind(current.organization).bind(proposal).bind(payload).execute(&mut *tx).await?;
        if changed {
            sqlx::query("UPDATE proposals SET delivery_status=$2,version=$3,updated_at=clock_timestamp() WHERE organization_id=$1 AND id=$4")
                .bind(current.organization).bind(next.as_str()).bind(next_version).bind(proposal).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(DeliveryTransitionResult {
            proposal_id: proposal,
            request_id: request.request_id,
            status: next,
            evidence_reference: request.evidence_reference,
            version: next_version,
            changed,
            replayed: false,
        })
    }

    async fn current(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        actor: Uuid,
        proposal: Uuid,
    ) -> Result<Current, DeliveryError> {
        sqlx::query_as::<_, Current>(
            "SELECT p.organization_id AS organization,p.repository_id AS repository,r.remote_id,r.installation_id,
                    r.ref_configuration_version,p.author_id AS author,m.role,m.review_domains AS domains,
                    p.state,p.delivery_status AS status,p.version
             FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
             JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=$1
             JOIN users u ON u.id=m.user_id AND u.status='ACTIVE'
             WHERE p.id=$2 FOR UPDATE OF p FOR SHARE OF m,u",
        )
        .bind(actor)
        .bind(proposal)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(DeliveryError::NotFound)
    }

    async fn transaction(&self) -> Result<Transaction<'_, Postgres>, DeliveryError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='5s'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout='10s'")
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

fn next_is_implemented(status: DeliveryStatus) -> bool {
    status == DeliveryStatus::Implemented
}

fn authorize_implementation(
    actor: Uuid,
    current: &Current,
    expected_version: i64,
) -> Result<(), DeliveryError> {
    if !matches!(
        current.state.as_str(),
        "DRAFT" | "IN_REVIEW" | "CHANGES_REQUESTED" | "APPROVED" | "MERGED"
    ) {
        return Err(DeliveryError::StateChanged);
    }
    if current.version != expected_version || current.version == i64::MAX {
        return Err(DeliveryError::Stale);
    }
    if current.author == actor
        || !matches!(current.role.as_str(), "REVIEWER" | "MAINTAINER" | "ADMIN")
        || !current.domains.iter().any(|domain| domain == "DEVELOPMENT")
    {
        return Err(DeliveryError::Forbidden);
    }
    Ok(())
}
