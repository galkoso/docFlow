//! Delivery state is evidence about implementation and release, not a synonym
//! for proposal merge. Provider and product-review evidence must be supplied by
//! server-side readers before this policy can authorize a transition.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
        return DeliveryDecision::InvalidTransition;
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
}
