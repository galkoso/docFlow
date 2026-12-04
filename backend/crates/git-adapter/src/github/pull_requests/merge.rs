use super::*;
use crate::pull_requests::{
    PullRequestMergeProvider, PullRequestNumber, PullRequestProvider, PullRequestScope,
    PullRequestState, SquashCommitMessage, SquashMergeReceipt,
};

#[async_trait]
impl PullRequestMergeProvider for GitHub {
    async fn squash_merge(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        expected_head: &CommitSha,
        message: &SquashCommitMessage,
    ) -> Result<SquashMergeReceipt, PullRequestError> {
        self.pr_scope(scope)?;
        // Preflight exact provider identity, state, draft bit and head. GitHub's
        // sha parameter below remains the race guard for changes after this read.
        let current = self.pull_request(scope, number).await?;
        if current.state != PullRequestState::Open {
            return Err(PullRequestError::NotOpen);
        }
        if current.draft {
            return Err(PullRequestError::Draft);
        }
        if &current.head != expected_head {
            return Err(PullRequestError::HeadMismatch);
        }
        let response = self
            .client
            .put(format!(
                "{}/repos/{}/pulls/{}/merge",
                self.rest_base,
                self.repository,
                number.get()
            ))
            .json(&json!({
                "sha": expected_head.as_str(),
                "merge_method": "squash",
                "commit_title": message.title(),
                "commit_message": message.body()
            }))
            .send()
            .await
            .map_err(|_| PullRequestError::Provider(GitError::ResultUnknown))?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            return Err(PullRequestError::HeadMismatch);
        }
        if status == StatusCode::NOT_FOUND {
            return Err(PullRequestError::NotFound);
        }
        if status.is_success() && status != StatusCode::OK {
            return Err(PullRequestError::Provider(GitError::ResultUnknown));
        }
        let value = Self::response(response, true)
            .await
            .map_err(PullRequestError::Provider)?;
        let merge_commit = value["sha"]
            .as_str()
            .and_then(|sha| CommitSha::parse(sha).ok())
            .ok_or(PullRequestError::Provider(GitError::ResultUnknown))?;
        if value["merged"].as_bool() != Some(true) {
            return Err(PullRequestError::Provider(GitError::ProviderRejected));
        }
        Ok(SquashMergeReceipt {
            number,
            expected_head: expected_head.clone(),
            merge_commit,
        })
    }
}
