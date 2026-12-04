use super::*;
use crate::pull_requests::{
    PullRequestLifecycle, PullRequestLifecycleProvider, PullRequestRepositoryScope,
};

#[async_trait]
impl PullRequestLifecycleProvider for GitHub {
    async fn pull_request_lifecycle(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError> {
        self.pr_scope(scope)?;
        let response = self
            .client
            .get(format!(
                "{}/repos/{}/pulls/{}",
                self.rest_base,
                self.repository,
                number.get()
            ))
            .send()
            .await
            .map_err(|_| PullRequestError::Provider(GitError::ProviderUnavailable))?;
        let value = Self::pr_response(response, false).await?;
        let identity = self.pr_identity(scope, &value)?;
        if identity.number != number
            || value.get("merged").and_then(Value::as_bool)
                != Some(identity.state == PullRequestState::Merged)
        {
            return Err(PullRequestError::InvalidResponse);
        }
        let closed_at = match value.get("closed_at") {
            Some(Value::Null) => None,
            Some(Value::String(time)) => Some(
                chrono::DateTime::parse_from_rfc3339(time)
                    .map_err(|_| PullRequestError::InvalidResponse)?
                    .with_timezone(&chrono::Utc),
            ),
            _ => return Err(PullRequestError::InvalidResponse),
        };
        if closed_at.is_some() != (identity.state != PullRequestState::Open) {
            return Err(PullRequestError::InvalidResponse);
        }
        let candidate = match value.get("merge_commit_sha") {
            Some(Value::Null) => None,
            Some(Value::String(sha)) => {
                Some(CommitSha::parse(sha).map_err(|_| PullRequestError::InvalidResponse)?)
            }
            _ => return Err(PullRequestError::InvalidResponse),
        };
        let merge_commit = if identity.state == PullRequestState::Merged {
            Some(candidate.ok_or(PullRequestError::InvalidResponse)?)
        } else {
            None
        };
        Ok(PullRequestLifecycle {
            id: identity.id,
            node_id: identity.node_id,
            number: identity.number,
            repository_id: identity.repository_id,
            branch: identity.branch,
            head: identity.head,
            target: identity.target,
            state: identity.state,
            draft: identity.draft,
            url: identity.url,
            closed_at,
            merged_at: identity.merged_at,
            merge_commit,
        })
    }

    async fn pull_request_lifecycle_in_repository(
        &self,
        scope: &PullRequestRepositoryScope,
        number: PullRequestNumber,
    ) -> Result<PullRequestLifecycle, PullRequestError> {
        if self.repository_id != Some(scope.repository_id()) {
            return Err(PullRequestError::InvalidInput);
        }
        let response = self
            .client
            .get(format!(
                "{}/repos/{}/pulls/{}",
                self.rest_base,
                self.repository,
                number.get()
            ))
            .send()
            .await
            .map_err(|_| PullRequestError::Provider(GitError::ProviderUnavailable))?;
        let value = Self::pr_response(response, false).await?;
        let branch = value["head"]["ref"]
            .as_str()
            .ok_or(PullRequestError::InvalidResponse)
            .and_then(|branch| {
                specspace_domain::BranchName::parse(branch.to_owned())
                    .map_err(|_| PullRequestError::InvalidResponse)
            })?;
        let branch_scope = PullRequestScope::new(scope.repository_id(), branch)
            .map_err(|_| PullRequestError::InvalidResponse)?;
        let identity = self.pr_identity(&branch_scope, &value)?;
        if identity.number != number
            || value.get("merged").and_then(Value::as_bool)
                != Some(identity.state == PullRequestState::Merged)
        {
            return Err(PullRequestError::InvalidResponse);
        }
        let closed_at = match value.get("closed_at") {
            Some(Value::Null) => None,
            Some(Value::String(time)) => Some(
                chrono::DateTime::parse_from_rfc3339(time)
                    .map_err(|_| PullRequestError::InvalidResponse)?
                    .with_timezone(&chrono::Utc),
            ),
            _ => return Err(PullRequestError::InvalidResponse),
        };
        if closed_at.is_some() != (identity.state != PullRequestState::Open) {
            return Err(PullRequestError::InvalidResponse);
        }
        let candidate = match value.get("merge_commit_sha") {
            Some(Value::Null) => None,
            Some(Value::String(sha)) => {
                Some(CommitSha::parse(sha).map_err(|_| PullRequestError::InvalidResponse)?)
            }
            _ => return Err(PullRequestError::InvalidResponse),
        };
        let merge_commit = if identity.state == PullRequestState::Merged {
            Some(candidate.ok_or(PullRequestError::InvalidResponse)?)
        } else {
            None
        };
        Ok(PullRequestLifecycle {
            id: identity.id,
            node_id: identity.node_id,
            number: identity.number,
            repository_id: identity.repository_id,
            branch: identity.branch,
            head: identity.head,
            target: identity.target,
            state: identity.state,
            draft: identity.draft,
            url: identity.url,
            closed_at,
            merged_at: identity.merged_at,
            merge_commit,
        })
    }
}
