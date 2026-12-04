//! Pure merge gate. This is a policy decision over freshly captured facts, not
//! a capability to invoke a Git provider; durable admission must fence and
//! recheck every input before and after provider IO.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MergeRequest {
    pub request_id: Uuid,
    pub expected_fingerprint: String,
}

#[derive(Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MergeAccepted {
    pub proposal_id: Uuid,
    pub snapshot_id: Uuid,
    pub operation_id: Uuid,
    pub job_id: Uuid,
    pub replayed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeGateFacts {
    pub maintainer: bool,
    pub approved_snapshot: bool,
    pub active_reviewers: bool,
    pub no_blocking_threads: bool,
    pub no_blocking_questions: bool,
    pub required_checks_succeeded: bool,
    pub target_matches_review: bool,
    pub conflict_free: bool,
    pub pull_request_open_and_owned: bool,
    pub native_protection_enforced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeGateFailure {
    MaintainerRequired,
    SnapshotNotApproved,
    ReviewerAuthorityChanged,
    BlockingThreads,
    BlockingQuestions,
    RequiredChecksIncomplete,
    TargetChanged,
    Conflict,
    PullRequestUnavailable,
    NativeProtectionUnproven,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeWritePhase {
    NotStarted,
    Started,
    Resolved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeWriteDecision {
    StartProviderMerge,
    ObserveProvider,
    ReturnStoredResult,
    Reject(MergeGateFailure),
}

/// Returns the first failed gate in policy order. Provider writes remain
/// forbidden until a durable journal records an authorization marker.
pub fn assess_merge_gate(facts: MergeGateFacts) -> Result<(), MergeGateFailure> {
    let gates = [
        (facts.maintainer, MergeGateFailure::MaintainerRequired),
        (
            facts.approved_snapshot,
            MergeGateFailure::SnapshotNotApproved,
        ),
        (
            facts.active_reviewers,
            MergeGateFailure::ReviewerAuthorityChanged,
        ),
        (facts.no_blocking_threads, MergeGateFailure::BlockingThreads),
        (
            facts.no_blocking_questions,
            MergeGateFailure::BlockingQuestions,
        ),
        (
            facts.required_checks_succeeded,
            MergeGateFailure::RequiredChecksIncomplete,
        ),
        (facts.target_matches_review, MergeGateFailure::TargetChanged),
        (facts.conflict_free, MergeGateFailure::Conflict),
        (
            facts.pull_request_open_and_owned,
            MergeGateFailure::PullRequestUnavailable,
        ),
        (
            facts.native_protection_enforced,
            MergeGateFailure::NativeProtectionUnproven,
        ),
    ];
    gates
        .into_iter()
        .find_map(|(passed, failure)| (!passed).then_some(failure))
        .map_or(Ok(()), Err)
}

/// Once a write marker exists, recovery must observe the provider and reconcile
/// the original outcome. It must never send a second squash request.
pub fn decide_merge_write(facts: MergeGateFacts, phase: MergeWritePhase) -> MergeWriteDecision {
    match phase {
        MergeWritePhase::Started => MergeWriteDecision::ObserveProvider,
        MergeWritePhase::Resolved => MergeWriteDecision::ReturnStoredResult,
        MergeWritePhase::NotStarted => match assess_merge_gate(facts) {
            Ok(()) => MergeWriteDecision::StartProviderMerge,
            Err(failure) => MergeWriteDecision::Reject(failure),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_pass() -> MergeGateFacts {
        MergeGateFacts {
            maintainer: true,
            approved_snapshot: true,
            active_reviewers: true,
            no_blocking_threads: true,
            no_blocking_questions: true,
            required_checks_succeeded: true,
            target_matches_review: true,
            conflict_free: true,
            pull_request_open_and_owned: true,
            native_protection_enforced: true,
        }
    }

    #[test]
    fn every_merge_condition_is_required() {
        assert_eq!(assess_merge_gate(all_pass()), Ok(()));
        let mut facts = all_pass();
        facts.maintainer = false;
        assert_eq!(
            assess_merge_gate(facts),
            Err(MergeGateFailure::MaintainerRequired)
        );

        for (facts, expected) in [
            (
                {
                    let mut f = all_pass();
                    f.approved_snapshot = false;
                    f
                },
                MergeGateFailure::SnapshotNotApproved,
            ),
            (
                {
                    let mut f = all_pass();
                    f.active_reviewers = false;
                    f
                },
                MergeGateFailure::ReviewerAuthorityChanged,
            ),
            (
                {
                    let mut f = all_pass();
                    f.no_blocking_threads = false;
                    f
                },
                MergeGateFailure::BlockingThreads,
            ),
            (
                {
                    let mut f = all_pass();
                    f.no_blocking_questions = false;
                    f
                },
                MergeGateFailure::BlockingQuestions,
            ),
            (
                {
                    let mut f = all_pass();
                    f.required_checks_succeeded = false;
                    f
                },
                MergeGateFailure::RequiredChecksIncomplete,
            ),
            (
                {
                    let mut f = all_pass();
                    f.target_matches_review = false;
                    f
                },
                MergeGateFailure::TargetChanged,
            ),
            (
                {
                    let mut f = all_pass();
                    f.conflict_free = false;
                    f
                },
                MergeGateFailure::Conflict,
            ),
            (
                {
                    let mut f = all_pass();
                    f.pull_request_open_and_owned = false;
                    f
                },
                MergeGateFailure::PullRequestUnavailable,
            ),
            (
                {
                    let mut f = all_pass();
                    f.native_protection_enforced = false;
                    f
                },
                MergeGateFailure::NativeProtectionUnproven,
            ),
        ] {
            assert_eq!(assess_merge_gate(facts), Err(expected));
        }
    }

    #[test]
    fn earlier_authority_failures_take_precedence() {
        let mut facts = all_pass();
        facts.maintainer = false;
        facts.target_matches_review = false;
        assert_eq!(
            assess_merge_gate(facts),
            Err(MergeGateFailure::MaintainerRequired)
        );
    }

    #[test]
    fn started_and_resolved_writes_are_never_reissued() {
        let mut facts = all_pass();
        facts.maintainer = false;
        assert_eq!(
            decide_merge_write(facts, MergeWritePhase::Started),
            MergeWriteDecision::ObserveProvider
        );
        assert_eq!(
            decide_merge_write(facts, MergeWritePhase::Resolved),
            MergeWriteDecision::ReturnStoredResult
        );
        assert_eq!(
            decide_merge_write(facts, MergeWritePhase::NotStarted),
            MergeWriteDecision::Reject(MergeGateFailure::MaintainerRequired)
        );
    }
}
