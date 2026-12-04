//! Positive native protection witnesses. This is not site approval, credential
//! identity verification, a current required-check result, or permission to merge.
use crate::{book::BookError, comparison_reader::RepositoryBinding};
use async_trait::async_trait;
use specspace_git_adapter::{
    checks::CHECK_NAME,
    enforcement::{BypassActor, NativeEnforcement, NativeEnforcementProvider, NativeRule},
};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum EnforcementProviderError {
    BindingChanged,
    Source(BookError),
}
#[async_trait]
pub trait EnforcementProviderFactory: Send + Sync {
    /// Numeric GitHub App identity selected by the server credential. Unknown
    /// identity must not be treated as the repository's configured check app.
    fn configured_app_id(&self) -> Option<u64> {
        None
    }
    async fn enforcement_provider_bound(
        &self,
        binding: &RepositoryBinding,
    ) -> Result<Arc<dyn NativeEnforcementProvider>, EnforcementProviderError>;
}
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct NativeProtectionAssessment {
    pub required_pull_request: bool,
    pub app_bound_policy_check: bool,
    pub up_to_date_target: bool,
    pub app_only_updates: bool,
    pub force_push_blocked: bool,
    pub deletion_blocked: bool,
    pub squash_configured: bool,
    pub hidden_bypass_lists: bool,
}
impl NativeProtectionAssessment {
    pub fn fully_enforced(&self) -> bool {
        self.required_pull_request
            && self.app_bound_policy_check
            && self.up_to_date_target
            && self.app_only_updates
            && self.force_push_blocked
            && self.deletion_blocked
    }
}
pub fn assess(facts: &NativeEnforcement) -> NativeProtectionAssessment {
    let app = facts.scope.app_id();
    let check_matches = |name: &str, id: Option<u64>| name == CHECK_NAME && id == Some(app);
    let mut a = NativeProtectionAssessment {
        squash_configured: facts.squash_enabled,
        ..Default::default()
    };
    for set in &facts.rulesets {
        let no_bypass = set.bypass.as_ref().is_some_and(Vec::is_empty);
        let app_only = set.bypass.as_ref().is_some_and(|actors| {
            !actors.is_empty()
                && actors.iter().all(
                    |actor| matches!(actor,BypassActor::Integration{app_id,..} if *app_id==app),
                )
        });
        let app_bypasses = set.bypass.as_ref().is_some_and(|actors| {
            actors
                .iter()
                .any(|actor| matches!(actor,BypassActor::Integration{app_id,..} if *app_id==app))
        });
        a.hidden_bypass_lists |= set.bypass.is_none();
        for rule in &set.rules {
            match rule {
                NativeRule::PullRequest { squash_allowed } => {
                    a.required_pull_request |= no_bypass;
                    if *squash_allowed == Some(false) && !app_bypasses {
                        a.squash_configured = false;
                    }
                }
                NativeRule::StatusChecks { strict, checks } if no_bypass => {
                    a.app_bound_policy_check |=
                        checks.iter().any(|c| check_matches(&c.context, c.app_id));
                    a.up_to_date_target |= *strict && !checks.is_empty();
                }
                NativeRule::Update {
                    allows_fetch_and_merge: false,
                } => a.app_only_updates |= app_only,
                NativeRule::NonFastForward => a.force_push_blocked |= no_bypass,
                NativeRule::Deletion => a.deletion_blocked |= no_bypass,
                _ => {}
            }
        }
    }
    if let Some(c) = &facts.classic
        && c.enforce_admins
    {
        a.required_pull_request |= c.require_pr && c.pr_bypass_empty == Some(true);
        a.app_bound_policy_check |= c.checks.iter().any(|c| check_matches(&c.context, c.app_id));
        a.up_to_date_target |= c.strict && !c.checks.is_empty();
        // Classic push restrictions still admit repository administrators. They
        // cannot establish that the configured App is the only main writer.
        a.force_push_blocked |= c.allow_force_pushes == Some(false);
        a.deletion_blocked |= c.allow_deletions == Some(false);
    }
    a
}
#[cfg(test)]
mod tests;
