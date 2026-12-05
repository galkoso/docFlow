//! Delivery state is evidence about implementation and release, not a synonym
//! for proposal merge. The persistence layer constructs these evidence facts
//! from authorized reviewer attestations and validated references; client
//! booleans must never be trusted directly.

use crate::{comparison_reader::RepositoryBinding, pr_sync::PrProviderError};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Resolves an external PR URL only to a GitHub repository already registered
/// in the same organization and installation as the proposal.
#[async_trait]
pub trait DevelopmentRepositoryResolver: Send + Sync {
    async fn resolve(
        &self,
        organization: Uuid,
        installation_id: u64,
        owner: &str,
        repository: &str,
    ) -> Result<RepositoryBinding, PrProviderError>;
}

#[derive(Clone, Debug, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RegisteredDevelopmentRepository {
    pub id: Uuid,
    pub github_full_name: String,
    pub remote_id: u64,
    pub installation_id: u64,
}

#[async_trait]
pub trait DevelopmentRepositoryRegistrar: Send + Sync {
    async fn register(
        &self,
        actor: Uuid,
        organization: Uuid,
        remote_id: u64,
        installation_id: u64,
        github_full_name: &str,
    ) -> Result<RegisteredDevelopmentRepository, &'static str>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum DeliveryStatus {
    Planned,
    Implemented,
    Released,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "PLANNED",
            Self::Implemented => "IMPLEMENTED",
            Self::Released => "RELEASED",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "PLANNED" => Some(Self::Planned),
            "IMPLEMENTED" => Some(Self::Implemented),
            "RELEASED" => Some(Self::Released),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeliveryTransitionRequest {
    pub request_id: Uuid,
    pub expected_version: i64,
    pub status: DeliveryStatus,
    pub evidence_reference: Option<String>,
    #[serde(default)]
    pub planned_explicit: bool,
}

impl DeliveryTransitionRequest {
    pub fn normalize(&mut self) -> Result<(), &'static str> {
        if self.request_id.is_nil() || self.expected_version < 1 {
            return Err("INVALID_DELIVERY_TRANSITION");
        }
        self.evidence_reference = self
            .evidence_reference
            .take()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        if self
            .evidence_reference
            .as_ref()
            .is_some_and(|value| value.len() > 2000 || !secure_reference(value))
        {
            return Err("INVALID_DELIVERY_EVIDENCE");
        }
        match self.status {
            DeliveryStatus::Planned => {
                if !self.planned_explicit || self.evidence_reference.is_some() {
                    return Err("INVALID_PLANNED_DECISION");
                }
            }
            DeliveryStatus::Implemented | DeliveryStatus::Released => {
                if self.evidence_reference.is_none() {
                    return Err("DELIVERY_EVIDENCE_REQUIRED");
                }
                if self.planned_explicit {
                    return Err("INVALID_DELIVERY_TRANSITION");
                }
                if self.status == DeliveryStatus::Implemented
                    && !self
                        .evidence_reference
                        .as_deref()
                        .is_some_and(github_pull_reference)
                {
                    return Err("DEVELOPMENT_PULL_REQUEST_REQUIRED");
                }
            }
        }
        Ok(())
    }

    pub fn development_pull_request_number(&self) -> Option<u64> {
        self.evidence_reference
            .as_deref()
            .and_then(github_pull_number)
    }

    pub fn development_pull_request_repository(&self) -> Option<(String, String)> {
        self.evidence_reference
            .as_deref()
            .and_then(github_pull_repository)
    }

    pub fn evidence_reference(&self) -> Option<&str> {
        self.evidence_reference.as_deref()
    }

    pub fn fingerprint(&self, organization: Uuid, proposal: Uuid, actor: Uuid) -> String {
        format!(
            "{:x}",
            Sha256::digest(
                serde_json::to_vec(&(
                    "specspace-delivery-transition-v1",
                    organization,
                    proposal,
                    actor,
                    self.expected_version,
                    self.status,
                    &self.evidence_reference,
                    self.planned_explicit,
                ))
                .expect("bounded delivery transition serializes")
            )
        )
    }
}

fn github_pull_reference(value: &str) -> bool {
    github_pull_number(value).is_some()
}

fn github_pull_number(value: &str) -> Option<u64> {
    let Ok(url) = url::Url::parse(value) else {
        return None;
    };
    if url.host_str() != Some("github.com") || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let segments = url.path_segments().map(Iterator::collect::<Vec<_>>)?;
    if segments.len() != 4
        || segments[0].is_empty()
        || segments[1].is_empty()
        || segments[2] != "pull"
    {
        return None;
    }
    let number = segments[3].parse::<u64>().ok()?;
    (number > 0).then_some(number)
}

fn github_pull_repository(value: &str) -> Option<(String, String)> {
    let url = url::Url::parse(value).ok()?;
    if url.host_str() != Some("github.com") || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let segments = url.path_segments().map(Iterator::collect::<Vec<_>>)?;
    if segments.len() != 4
        || segments[2] != "pull"
        || segments[0].is_empty()
        || segments[1].is_empty()
    {
        return None;
    }
    Some((segments[0].to_owned(), segments[1].to_owned()))
}

fn secure_reference(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeliveryTransitionResult {
    pub proposal_id: Uuid,
    pub request_id: Uuid,
    pub status: DeliveryStatus,
    pub evidence_reference: Option<String>,
    pub version: i64,
    pub changed: bool,
    pub replayed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeliveryEvidence {
    /// A development pull request linked to this proposal is confirmed merged.
    pub merged_development_pr: bool,
    /// A release URL or immutable deployment reference was supplied and
    /// validated by the caller.
    pub release_reference: bool,
    /// A current, independent product-domain approval covers this transition.
    pub product_approval: bool,
    /// PLANNED must be an explicit product decision, never an inferred default.
    pub planned_explicit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryDecision {
    Allowed,
    ProductApprovalRequired,
    PlannedMustBeExplicit,
    MergedDevelopmentPrRequired,
    ReleaseEvidenceRequired,
    InvalidTransition,
}

/// Assess an explicitly requested status change. No proposal merge, development
/// PR link, or release claim is treated as stronger evidence than it proves.
pub fn assess_delivery_transition(
    current: DeliveryStatus,
    requested: DeliveryStatus,
    evidence: DeliveryEvidence,
) -> DeliveryDecision {
    if current == requested {
        return if current == DeliveryStatus::Planned
            && evidence.planned_explicit
            && evidence.product_approval
        {
            DeliveryDecision::Allowed
        } else {
            DeliveryDecision::InvalidTransition
        };
    }
    match requested {
        DeliveryStatus::Planned => {
            if !evidence.planned_explicit {
                DeliveryDecision::PlannedMustBeExplicit
            } else if !evidence.product_approval {
                DeliveryDecision::ProductApprovalRequired
            } else if current == DeliveryStatus::Released {
                DeliveryDecision::InvalidTransition
            } else {
                DeliveryDecision::Allowed
            }
        }
        DeliveryStatus::Implemented => {
            if !evidence.merged_development_pr {
                DeliveryDecision::MergedDevelopmentPrRequired
            } else if current == DeliveryStatus::Released {
                DeliveryDecision::InvalidTransition
            } else {
                DeliveryDecision::Allowed
            }
        }
        DeliveryStatus::Released => {
            if current != DeliveryStatus::Implemented {
                DeliveryDecision::InvalidTransition
            } else if !evidence.release_reference {
                DeliveryDecision::ReleaseEvidenceRequired
            } else if !evidence.product_approval {
                DeliveryDecision::ProductApprovalRequired
            } else {
                DeliveryDecision::Allowed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence() -> DeliveryEvidence {
        DeliveryEvidence {
            merged_development_pr: false,
            release_reference: false,
            product_approval: false,
            planned_explicit: false,
        }
    }

    #[test]
    fn planned_requires_an_explicit_product_decision() {
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Implemented,
                DeliveryStatus::Planned,
                evidence()
            ),
            DeliveryDecision::PlannedMustBeExplicit
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Implemented,
                DeliveryStatus::Planned,
                DeliveryEvidence {
                    planned_explicit: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::ProductApprovalRequired
        );
    }

    #[test]
    fn implementation_requires_a_merged_development_pr() {
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Planned,
                DeliveryStatus::Implemented,
                evidence()
            ),
            DeliveryDecision::MergedDevelopmentPrRequired
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Planned,
                DeliveryStatus::Implemented,
                DeliveryEvidence {
                    merged_development_pr: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::Allowed
        );
    }

    #[test]
    fn release_requires_implementation_release_evidence_and_product_approval() {
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Planned,
                DeliveryStatus::Released,
                DeliveryEvidence {
                    release_reference: true,
                    product_approval: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::InvalidTransition
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Implemented,
                DeliveryStatus::Released,
                evidence()
            ),
            DeliveryDecision::ReleaseEvidenceRequired
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Implemented,
                DeliveryStatus::Released,
                DeliveryEvidence {
                    release_reference: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::ProductApprovalRequired
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Implemented,
                DeliveryStatus::Released,
                DeliveryEvidence {
                    release_reference: true,
                    product_approval: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::Allowed
        );
    }

    #[test]
    fn identical_and_downgrade_transitions_from_released_are_rejected() {
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Released,
                DeliveryStatus::Released,
                evidence()
            ),
            DeliveryDecision::InvalidTransition
        );
        assert_eq!(
            assess_delivery_transition(
                DeliveryStatus::Released,
                DeliveryStatus::Implemented,
                DeliveryEvidence {
                    merged_development_pr: true,
                    ..evidence()
                }
            ),
            DeliveryDecision::InvalidTransition
        );
    }

    #[test]
    fn implementation_evidence_must_be_a_github_pull_request_url() {
        let mut request = DeliveryTransitionRequest {
            request_id: Uuid::new_v4(),
            expected_version: 1,
            status: DeliveryStatus::Implemented,
            evidence_reference: Some("https://example.test/not-a-pull-request".into()),
            planned_explicit: false,
        };
        assert_eq!(
            request.normalize(),
            Err("DEVELOPMENT_PULL_REQUEST_REQUIRED")
        );
        request.evidence_reference = Some("https://github.com/example/service/pull/42".into());
        assert_eq!(request.normalize(), Ok(()));
    }
}
