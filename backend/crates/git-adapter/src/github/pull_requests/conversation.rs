use super::*;
use crate::pull_requests::{
    MAX_PR_COMMENT_BYTES, MAX_PR_PAGES, PullRequestComment, PullRequestCommentContent,
    PullRequestCommentListing, PullRequestConversationProvider, PullRequestError,
    PullRequestNumber, PullRequestPage, PullRequestScope,
};

fn comment(value: &Value) -> Result<PullRequestComment, PullRequestError> {
    let id = value["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or(PullRequestError::InvalidResponse)?;
    let node_id = value["node_id"]
        .as_str()
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 255
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-=/+".contains(&byte))
        })
        .ok_or(PullRequestError::InvalidResponse)?
        .to_owned();
    let author = value["user"]["login"]
        .as_str()
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 100
                && value.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or(PullRequestError::InvalidResponse)?
        .to_owned();
    let body = value["body"]
        .as_str()
        .filter(|value| value.len() <= MAX_PR_COMMENT_BYTES && !value.contains('\0'))
        .ok_or(PullRequestError::InvalidResponse)?
        .to_owned();
    let date = |key| {
        value[key]
            .as_str()
            .ok_or(PullRequestError::InvalidResponse)
            .and_then(|value| {
                chrono::DateTime::parse_from_rfc3339(value)
                    .map(|date| date.with_timezone(&chrono::Utc))
                    .map_err(|_| PullRequestError::InvalidResponse)
            })
    };
    let created_at = date("created_at")?;
    let updated_at = date("updated_at")?;
    if updated_at < created_at {
        return Err(PullRequestError::InvalidResponse);
    }
    Ok(PullRequestComment {
        id,
        node_id,
        author,
        body,
        created_at,
        updated_at,
    })
}

#[async_trait]
impl PullRequestConversationProvider for GitHub {
    async fn pull_request_comments(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        page: PullRequestPage,
    ) -> Result<PullRequestCommentListing, PullRequestError> {
        self.pr_scope(scope)?;
        let _ = self.pull_request(scope, number).await?;
        let response = self
            .client
            .get(format!(
                "{}/repos/{}/issues/{}/comments",
                self.rest_base,
                self.repository,
                number.get()
            ))
            .query(&[
                ("per_page", page.limit().to_string()),
                ("page", page.page().to_string()),
            ])
            .send()
            .await
            .map_err(|_| PullRequestError::Provider(GitError::ProviderUnavailable))?;
        let value = Self::response(response, false)
            .await
            .map_err(PullRequestError::Provider)?;
        let values = value
            .as_array()
            .filter(|items| items.len() <= page.limit() as usize)
            .ok_or(PullRequestError::InvalidResponse)?;
        let mut ids = std::collections::HashSet::new();
        let mut node_ids = std::collections::HashSet::new();
        let mut items = Vec::with_capacity(values.len());
        for value in values {
            let item = comment(value)?;
            if !ids.insert(item.id) || !node_ids.insert(item.node_id.clone()) {
                return Err(PullRequestError::InvalidResponse);
            }
            items.push(item);
        }
        let next = if items.len() == page.limit() as usize {
            if page.page() == MAX_PR_PAGES {
                return Err(PullRequestError::Provider(GitError::ResponseTooLarge));
            }
            Some(PullRequestPage::new(page.page() + 1, page.limit())?)
        } else {
            None
        };
        Ok(PullRequestCommentListing { items, next })
    }

    async fn create_pull_request_comment(
        &self,
        scope: &PullRequestScope,
        number: PullRequestNumber,
        content: &PullRequestCommentContent,
    ) -> Result<PullRequestComment, PullRequestError> {
        self.pr_scope(scope)?;
        let _ = self.pull_request(scope, number).await?;
        let marker = content.marker();
        for page_number in 1..=MAX_PR_PAGES {
            let page = PullRequestPage::new(page_number, 100)?;
            let listing = self.pull_request_comments(scope, number, page).await?;
            if let Some(existing) = listing
                .items
                .iter()
                .find(|item| item.body.contains(&marker))
            {
                return Ok(comment_from_existing(existing));
            }
            if listing.next.is_none() {
                break;
            }
            if page_number == MAX_PR_PAGES {
                return Err(PullRequestError::Provider(GitError::ResponseTooLarge));
            }
        }
        let body = format!("{}\n\n{}", content.body(), marker);
        let response = self
            .client
            .post(format!(
                "{}/repos/{}/issues/{}/comments",
                self.rest_base,
                self.repository,
                number.get()
            ))
            .json(&json!({ "body": body }))
            .send()
            .await
            .map_err(|_| PullRequestError::Provider(GitError::ResultUnknown))?;
        if response.status().is_success() && response.status() != StatusCode::CREATED {
            return Err(PullRequestError::Provider(GitError::ResultUnknown));
        }
        let value = Self::response(response, true)
            .await
            .map_err(|error| PullRequestError::Provider(error.uncertain_readback()))?;
        let posted =
            comment(&value).map_err(|_| PullRequestError::Provider(GitError::ResultUnknown))?;
        if !posted.body.contains(&marker) || posted.body != body {
            return Err(PullRequestError::Provider(GitError::ResultUnknown));
        }
        Ok(posted)
    }
}

fn comment_from_existing(comment: &PullRequestComment) -> PullRequestComment {
    PullRequestComment {
        id: comment.id,
        node_id: comment.node_id.clone(),
        author: comment.author.clone(),
        body: comment.body.clone(),
        created_at: comment.created_at,
        updated_at: comment.updated_at,
    }
}
