use super::*;
pub(super) fn text(v: &Value, max: usize) -> Result<&str, EnforcementError> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && !s.chars().any(char::is_control))
        .ok_or(EnforcementError::InvalidResponse)
}
pub(super) fn id(v: &Value) -> Result<u64, EnforcementError> {
    v.as_u64()
        .filter(|v| *v > 0 && *v <= i64::MAX as u64)
        .ok_or(EnforcementError::InvalidResponse)
}
fn boolean(v: &Value) -> Result<bool, EnforcementError> {
    v.as_bool().ok_or(EnforcementError::InvalidResponse)
}
fn array(v: &Value) -> Result<&Vec<Value>, EnforcementError> {
    v.as_array()
        .filter(|v| v.len() <= MAX_NATIVE_RULES)
        .ok_or(EnforcementError::Incomplete)
}
pub(super) fn source(g: &GitHub, kind: &str, s: &str) -> Result<(), EnforcementError> {
    let matches = match kind {
        "Repository" => s.eq_ignore_ascii_case(&g.repository),
        "Organization" => s.eq_ignore_ascii_case(&g.owner),
        "Enterprise" => s.len() <= 100 && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(EnforcementError::IdentityMismatch)
    }
}
fn checks(v: &Value, app_field: &str) -> Result<Vec<RequiredCheck>, EnforcementError> {
    let mut result = vec![];
    let mut seen = HashSet::new();
    for row in array(v)? {
        let context = text(&row["context"], 256)?.to_owned();
        if !seen.insert(context.clone()) {
            return Err(EnforcementError::InvalidResponse);
        }
        let app_id = match row.get(app_field) {
            None | Some(Value::Null) => None,
            Some(v) if v.as_i64().is_some_and(|v| v == 0 || v == -1) => None,
            Some(v) => Some(id(v)?),
        };
        result.push(RequiredCheck { context, app_id });
    }
    result.sort();
    Ok(result)
}
pub(super) fn rule(v: &Value) -> Result<NativeRule, EnforcementError> {
    let kind = text(&v["type"], 64)?;
    let p = &v["parameters"];
    if kind == "pull_request" && !p.is_object() {
        return Err(EnforcementError::InvalidResponse);
    }
    Ok(match kind {
        "pull_request" => NativeRule::PullRequest {
            squash_allowed: match p.get("allowed_merge_methods") {
                None => None,
                Some(v) => {
                    let methods = array(v)?;
                    if methods.is_empty()
                        || methods
                            .iter()
                            .any(|v| !matches!(v.as_str(), Some("squash" | "merge" | "rebase")))
                    {
                        return Err(EnforcementError::InvalidResponse);
                    }
                    Some(methods.iter().any(|v| v == "squash"))
                }
            },
        },
        "required_status_checks" => NativeRule::StatusChecks {
            strict: boolean(&p["strict_required_status_checks_policy"])?,
            checks: checks(&p["required_status_checks"], "integration_id")?,
        },
        "update" => NativeRule::Update {
            allows_fetch_and_merge: boolean(&p["update_allows_fetch_and_merge"])?,
        },
        "non_fast_forward" => NativeRule::NonFastForward,
        "deletion" => NativeRule::Deletion,
        _ => NativeRule::Other(kind.into()),
    })
}
pub(super) fn rules(v: &Value) -> Result<Vec<NativeRule>, EnforcementError> {
    let mut seen = HashSet::new();
    array(v)?
        .iter()
        .map(|v| {
            if !seen.insert(text(&v["type"], 64)?) {
                return Err(EnforcementError::InvalidResponse);
            }
            rule(v)
        })
        .collect()
}
pub(super) fn bypass(v: Option<&Value>) -> Result<Option<Vec<BypassActor>>, EnforcementError> {
    let Some(v) = v else { return Ok(None) };
    let mut actors = vec![];
    for row in array(v)? {
        let mode = text(&row["bypass_mode"], 16)?;
        if !matches!(mode, "always" | "pull_request" | "exempt") {
            return Err(EnforcementError::InvalidResponse);
        }
        actors.push(match text(&row["actor_type"], 32)? {
            "Integration" => BypassActor::Integration {
                app_id: id(&row["actor_id"])?,
                pull_request_only: mode == "pull_request",
            },
            "OrganizationAdmin" | "RepositoryRole" | "Team" | "DeployKey" | "User"
            | "EnterpriseOwner" | "EnterpriseRole" => BypassActor::Other,
            _ => return Err(EnforcementError::InvalidResponse),
        });
    }
    actors.sort();
    actors.dedup();
    Ok(Some(actors))
}
fn actor_ids(v: &Value) -> Result<Vec<u64>, EnforcementError> {
    array(v)?.iter().map(|v| id(&v["id"])).collect()
}
pub(super) fn classic(v: &Value) -> Result<ClassicProtection, EnforcementError> {
    let admins = boolean(&v["enforce_admins"]["enabled"])?;
    let reviews = &v["required_pull_request_reviews"];
    let require_pr = reviews.is_object();
    if !require_pr && !reviews.is_null() {
        return Err(EnforcementError::InvalidResponse);
    }
    let pr_bypass_empty = match reviews.get("bypass_pull_request_allowances") {
        None => None,
        Some(v) => {
            let users = actor_ids(&v["users"])?;
            let teams = actor_ids(&v["teams"])?;
            let apps = actor_ids(&v["apps"])?;
            Some(users.is_empty() && teams.is_empty() && apps.is_empty())
        }
    };
    let (push_apps, other_push_actors) = match v.get("restrictions") {
        Some(Value::Null) | None => (None, false),
        Some(v) => (
            Some(actor_ids(&v["apps"])?),
            !actor_ids(&v["users"])?.is_empty() || !actor_ids(&v["teams"])?.is_empty(),
        ),
    };
    let status = &v["required_status_checks"];
    let (strict, checks) = if status.is_null() {
        (false, vec![])
    } else {
        (
            boolean(&status["strict"])?,
            match status.get("checks") {
                None => vec![],
                Some(v) => checks(v, "app_id")?,
            },
        )
    };
    let optional_flag = |key: &str| -> Result<Option<bool>, EnforcementError> {
        v.get(key).map(|v| boolean(&v["enabled"])).transpose()
    };
    Ok(ClassicProtection {
        enforce_admins: admins,
        require_pr,
        pr_bypass_empty,
        push_apps,
        other_push_actors,
        strict,
        checks,
        allow_force_pushes: optional_flag("allow_force_pushes")?,
        allow_deletions: optional_flag("allow_deletions")?,
    })
}
