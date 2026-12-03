//! Read-only native Git protection facts. No serialization/Debug or configuration
//! writes. An observation is not a merge grant and must be revalidated by callers.
use crate::GitError;
use async_trait::async_trait;

pub const MAX_NATIVE_RULES: usize = 1024;
pub const MAX_NATIVE_RULESETS: usize = 64;
#[derive(Clone, PartialEq, Eq)]
pub struct EnforcementScope {
    repository_id: u64,
    app_id: u64,
}
impl EnforcementScope {
    pub fn new(repository_id: u64, app_id: u64) -> Result<Self, EnforcementError> {
        if [repository_id, app_id]
            .iter()
            .any(|v| *v == 0 || *v > i64::MAX as u64)
        {
            return Err(EnforcementError::InvalidInput);
        }
        Ok(Self {
            repository_id,
            app_id,
        })
    }
    pub fn repository_id(&self) -> u64 {
        self.repository_id
    }
    pub fn app_id(&self) -> u64 {
        self.app_id
    }
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct RequiredCheck {
    pub context: String,
    pub app_id: Option<u64>,
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum BypassActor {
    Integration {
        app_id: u64,
        pull_request_only: bool,
    },
    Other,
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum NativeRule {
    PullRequest {
        squash_allowed: Option<bool>,
    },
    StatusChecks {
        strict: bool,
        checks: Vec<RequiredCheck>,
    },
    Update {
        allows_fetch_and_merge: bool,
    },
    NonFastForward,
    Deletion,
    Other(String),
}
#[derive(Clone, PartialEq, Eq)]
pub struct ApplicableRuleset {
    pub id: u64,
    /// None means hidden, not empty. Only explicit lists support bypass proofs.
    pub bypass: Option<Vec<BypassActor>>,
    pub rules: Vec<NativeRule>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct ClassicProtection {
    pub enforce_admins: bool,
    pub require_pr: bool,
    pub pr_bypass_empty: Option<bool>,
    pub push_apps: Option<Vec<u64>>,
    pub other_push_actors: bool,
    pub strict: bool,
    pub checks: Vec<RequiredCheck>,
    pub allow_force_pushes: Option<bool>,
    pub allow_deletions: Option<bool>,
}
#[derive(Clone, PartialEq, Eq)]
pub struct NativeEnforcement {
    pub scope: EnforcementScope,
    pub squash_enabled: bool,
    pub rulesets: Vec<ApplicableRuleset>,
    /// Missing, hidden and inaccessible classic protection grant no proof.
    pub classic: Option<ClassicProtection>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnforcementError {
    InvalidInput,
    InvalidResponse,
    IdentityMismatch,
    ConfigurationChanged,
    Incomplete,
    NotAccessible,
    Provider(GitError),
}
#[async_trait]
pub trait NativeEnforcementProvider: Send + Sync {
    async fn native_enforcement(
        &self,
        scope: &EnforcementScope,
    ) -> Result<NativeEnforcement, EnforcementError>;
}
