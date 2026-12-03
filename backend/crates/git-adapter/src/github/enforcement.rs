use super::*;
use crate::enforcement::*;
use std::collections::BTreeMap;
mod parse;
#[cfg(test)]
mod tests;

impl GitHub {
    async fn enforcement_get(
        &self,
        suffix: &str,
        classic: bool,
    ) -> Result<Option<Value>, EnforcementError> {
        let base = format!("{}/repos/{}", self.rest_base, self.repository);
        let url = if suffix.is_empty() {
            base
        } else {
            format!("{base}/{suffix}")
        };
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| EnforcementError::Provider(GitError::ProviderUnavailable))?;
        let status = response.status();
        let throttled = response.headers().contains_key("retry-after")
            || response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|v| v == "0");
        if classic
            && (status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN && !throttled)
        {
            return Ok(None);
        }
        if status == StatusCode::NOT_FOUND {
            return Err(EnforcementError::NotAccessible);
        }
        if status.is_success() && status != StatusCode::OK {
            return Err(EnforcementError::InvalidResponse);
        }
        Self::response(response, false)
            .await
            .map(Some)
            .map_err(EnforcementError::Provider)
    }
}
#[async_trait]
impl NativeEnforcementProvider for GitHub {
    async fn native_enforcement(
        &self,
        scope: &EnforcementScope,
    ) -> Result<NativeEnforcement, EnforcementError> {
        if self.repository_id != Some(scope.repository_id()) {
            return Err(EnforcementError::InvalidInput);
        }
        // Verify repository identity/default branch before reading any settings.
        let metadata = self
            .enforcement_get("", false)
            .await?
            .ok_or(EnforcementError::InvalidResponse)?;
        if metadata["id"].as_u64() != Some(scope.repository_id())
            || metadata["full_name"]
                .as_str()
                .is_none_or(|v| !v.eq_ignore_ascii_case(&self.repository))
            || metadata["default_branch"].as_str() != Some("main")
        {
            return Err(EnforcementError::IdentityMismatch);
        }
        let squash_enabled = metadata["allow_squash_merge"]
            .as_bool()
            .ok_or(EnforcementError::InvalidResponse)?;
        let mut effective: BTreeMap<u64, (String, String, Vec<NativeRule>)> = BTreeMap::new();
        let mut seen = HashSet::new();
        let mut count = 0usize;
        for page in 1..=16 {
            let value = self
                .enforcement_get(
                    &format!("rules/branches/main?per_page=100&page={page}"),
                    false,
                )
                .await?
                .ok_or(EnforcementError::InvalidResponse)?;
            let rows = value
                .as_array()
                .filter(|v| v.len() <= 100)
                .ok_or(EnforcementError::InvalidResponse)?;
            count = count.saturating_add(rows.len());
            if count > MAX_NATIVE_RULES {
                return Err(EnforcementError::Incomplete);
            }
            for row in rows {
                let id = parse::id(&row["ruleset_id"])?;
                let kind = parse::text(&row["type"], 64)?;
                if !seen.insert((id, kind.to_owned())) {
                    return Err(EnforcementError::InvalidResponse);
                }
                let source_type = parse::text(&row["ruleset_source_type"], 32)?;
                let source = parse::text(&row["ruleset_source"], 201)?;
                parse::source(self, source_type, source)?;
                let entry = effective
                    .entry(id)
                    .or_insert_with(|| (source_type.into(), source.into(), vec![]));
                if entry.0 != source_type || !entry.1.eq_ignore_ascii_case(source) {
                    return Err(EnforcementError::IdentityMismatch);
                }
                entry.2.push(parse::rule(row)?);
            }
            if effective.len() > MAX_NATIVE_RULESETS {
                return Err(EnforcementError::Incomplete);
            }
            if rows.len() < 100 {
                break;
            }
            if page == 16 {
                return Err(EnforcementError::Incomplete);
            }
        }
        let mut rulesets = vec![];
        for (id, (source_type, source, mut rules)) in effective {
            let value = self
                .enforcement_get(&format!("rulesets/{id}?includes_parents=true"), false)
                .await?
                .ok_or(EnforcementError::InvalidResponse)?;
            if value["id"].as_u64() != Some(id)
                || value["source_type"].as_str() != Some(&source_type)
                || value["source"]
                    .as_str()
                    .is_none_or(|s| !s.eq_ignore_ascii_case(&source))
            {
                return Err(EnforcementError::IdentityMismatch);
            }
            if value["enforcement"].as_str() != Some("active")
                || value["target"].as_str() != Some("branch")
            {
                return Err(EnforcementError::ConfigurationChanged);
            }
            let mut detail = parse::rules(&value["rules"])?;
            rules.sort();
            detail.sort();
            if rules != detail {
                return Err(EnforcementError::ConfigurationChanged);
            }
            rulesets.push(ApplicableRuleset {
                id,
                rules,
                bypass: parse::bypass(value.get("bypass_actors"))?,
            });
        }
        let classic = self
            .enforcement_get("branches/main/protection", true)
            .await?
            .map(|v| parse::classic(&v))
            .transpose()?;
        Ok(NativeEnforcement {
            scope: scope.clone(),
            squash_enabled,
            rulesets,
            classic,
        })
    }
}
