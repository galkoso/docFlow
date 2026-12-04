use super::*;
use specspace_git_adapter::{
    checks::CommitCheckObservation,
    enforcement::{ApplicableRuleset, ClassicProtection, EnforcementScope, RequiredCheck},
};
fn check() -> RequiredCheck {
    RequiredCheck {
        context: CHECK_NAME.into(),
        app_id: Some(7),
    }
}
fn observation(context: &str, app_id: Option<u64>, state: CheckState) -> CommitCheckObservation {
    CommitCheckObservation {
        context: context.into(),
        app_id,
        state,
    }
}
fn facts() -> NativeEnforcement {
    NativeEnforcement {
        scope: EnforcementScope::new(42, 7).unwrap(),
        squash_enabled: true,
        classic: None,
        rulesets: vec![
            ApplicableRuleset {
                id: 1,
                bypass: Some(vec![]),
                rules: vec![
                    NativeRule::PullRequest {
                        squash_allowed: Some(true),
                    },
                    NativeRule::StatusChecks {
                        strict: true,
                        checks: vec![check()],
                    },
                    NativeRule::NonFastForward,
                    NativeRule::Deletion,
                ],
            },
            ApplicableRuleset {
                id: 2,
                bypass: Some(vec![BypassActor::Integration {
                    app_id: 7,
                    pull_request_only: true,
                }]),
                rules: vec![NativeRule::Update {
                    allows_fetch_and_merge: false,
                }],
            },
        ],
    }
}
#[test]
fn independent_non_bypassable_gates_and_app_only_update_restriction_establish_native_protection() {
    let a = assess(&facts());
    assert!(a.fully_enforced());
    assert!(a.squash_configured);
    assert!(!a.hidden_bypass_lists);
}

#[test]
fn required_contexts_must_succeed_on_the_exact_app_identity() {
    let mut f = facts();
    f.classic = Some(ClassicProtection {
        enforce_admins: true,
        require_pr: true,
        pr_bypass_empty: Some(true),
        push_apps: None,
        other_push_actors: true,
        strict: true,
        checks: vec![RequiredCheck {
            context: "legacy/build".into(),
            app_id: None,
        }],
        allow_force_pushes: Some(false),
        allow_deletions: Some(false),
    });
    assert_eq!(
        assess_required_checks(&f, &[]),
        RequiredChecksConclusion::Pending
    );
    assert_eq!(
        assess_required_checks(
            &f,
            &[
                observation(CHECK_NAME, Some(7), CheckState::Success),
                observation("legacy/build", None, CheckState::Success),
            ]
        ),
        RequiredChecksConclusion::Success
    );
    assert_eq!(
        assess_required_checks(
            &f,
            &[
                observation(CHECK_NAME, Some(8), CheckState::Success),
                observation("legacy/build", None, CheckState::Success),
            ]
        ),
        RequiredChecksConclusion::Pending
    );
    assert_eq!(
        assess_required_checks(
            &f,
            &[
                observation(CHECK_NAME, Some(7), CheckState::Success),
                observation("legacy/build", None, CheckState::Failure),
            ]
        ),
        RequiredChecksConclusion::Failure
    );
    assert_eq!(
        assess_required_checks(
            &f,
            &[
                observation(CHECK_NAME, Some(7), CheckState::Other),
                observation("legacy/build", None, CheckState::Success),
            ]
        ),
        RequiredChecksConclusion::Unknown
    );
}
#[test]
fn a_single_app_bypass_ruleset_cannot_enforce_checks_on_that_same_app() {
    let mut f = facts();
    let gate = f.rulesets.remove(0);
    f.rulesets[0].rules.extend(gate.rules);
    let a = assess(&f);
    assert!(a.app_only_updates);
    assert!(!a.app_bound_policy_check);
    assert!(!a.required_pull_request);
    assert!(!a.fully_enforced());
}
#[test]
fn missing_and_permissive_bypasses_cannot_be_inferred_as_empty() {
    for bypass in [
        None,
        Some(vec![BypassActor::Other]),
        Some(vec![BypassActor::Integration {
            app_id: 7,
            pull_request_only: false,
        }]),
    ] {
        let mut f = facts();
        f.rulesets[0].bypass = bypass.clone();
        let a = assess(&f);
        assert!(!a.fully_enforced());
        assert_eq!(a.hidden_bypass_lists, bypass.is_none());
    }
}
#[test]
fn unbound_or_wrong_app_checks_and_empty_strict_lists_are_insufficient() {
    for id in [None, Some(8)] {
        let mut f = facts();
        f.rulesets[0].rules[1] = NativeRule::StatusChecks {
            strict: true,
            checks: vec![RequiredCheck {
                app_id: id,
                ..check()
            }],
        };
        assert!(!assess(&f).app_bound_policy_check);
    }
    let mut f = facts();
    f.rulesets[0].rules[1] = NativeRule::StatusChecks {
        strict: true,
        checks: vec![],
    };
    assert!(!assess(&f).up_to_date_target);
    f.rulesets[0].rules[1] = NativeRule::StatusChecks {
        strict: false,
        checks: vec![check()],
    };
    assert!(!assess(&f).fully_enforced());
}
#[test]
fn every_mandatory_constraint_is_required_and_upstream_update_exceptions_do_not_count() {
    for index in 0..4 {
        let mut f = facts();
        f.rulesets[0].rules.remove(index);
        assert!(!assess(&f).fully_enforced());
    }
    let mut f = facts();
    f.rulesets[1].rules = vec![NativeRule::Update {
        allows_fetch_and_merge: true,
    }];
    assert!(!assess(&f).app_only_updates);
    for bypass in [
        Some(vec![]),
        None,
        Some(vec![BypassActor::Other]),
        Some(vec![BypassActor::Integration {
            app_id: 8,
            pull_request_only: true,
        }]),
    ] {
        let mut f = facts();
        f.rulesets[1].bypass = bypass;
        assert!(!assess(&f).app_only_updates);
    }
}
#[test]
fn squash_configuration_is_separate_from_protection_and_respects_applicable_method_limits() {
    let mut f = facts();
    f.squash_enabled = false;
    let a = assess(&f);
    assert!(a.fully_enforced());
    assert!(!a.squash_configured);
    f.squash_enabled = true;
    f.rulesets[0].rules[0] = NativeRule::PullRequest {
        squash_allowed: Some(false),
    };
    assert!(!assess(&f).squash_configured);
}
fn classic() -> ClassicProtection {
    ClassicProtection {
        enforce_admins: true,
        require_pr: true,
        pr_bypass_empty: Some(true),
        push_apps: Some(vec![7]),
        other_push_actors: false,
        strict: true,
        checks: vec![check()],
        allow_force_pushes: Some(false),
        allow_deletions: Some(false),
    }
}
#[test]
fn classic_protection_requires_administrator_enforcement_and_an_independent_update_guard() {
    let mut f = facts();
    f.rulesets.remove(0);
    f.classic = Some(classic());
    assert!(assess(&f).fully_enforced());
    f.classic.as_mut().unwrap().enforce_admins = false;
    assert!(!assess(&f).fully_enforced());
    f.classic = Some(ClassicProtection {
        pr_bypass_empty: None,
        ..classic()
    });
    assert!(!assess(&f).required_pull_request);
    f.classic = Some(classic());
    f.rulesets.clear();
    assert!(!assess(&f).app_only_updates);
    assert!(!assess(&f).fully_enforced());
}
#[test]
fn stronger_independent_witnesses_survive_extra_rules_with_hidden_bypasses() {
    let mut f = facts();
    f.rulesets.push(ApplicableRuleset {
        id: 3,
        bypass: None,
        rules: vec![NativeRule::Other("future_rule".into())],
    });
    let a = assess(&f);
    assert!(a.fully_enforced());
    assert!(a.hidden_bypass_lists);
    // Strict target and App-bound check requirements may be independent layers.
    f.rulesets[0].rules[1] = NativeRule::StatusChecks {
        strict: false,
        checks: vec![check()],
    };
    f.rulesets.push(ApplicableRuleset {
        id: 4,
        bypass: Some(vec![]),
        rules: vec![NativeRule::StatusChecks {
            strict: true,
            checks: vec![RequiredCheck {
                context: "ci/test".into(),
                app_id: None,
            }],
        }],
    });
    assert!(assess(&f).fully_enforced());
}
