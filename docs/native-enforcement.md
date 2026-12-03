# Native repository protection

## Implemented: read-only provider evidence and assessment

`NativeEnforcementProvider` reads protection facts for the server-bound repository
and fixed `main` branch. `EnforcementScope` binds numeric repository and expected
check-App identities. The models have no serialization, deserialization or Debug
implementation and provide no settings mutation or merge capability.

The GitHub reader:

1. Verifies numeric repository identity, canonical repository name and default
   branch before requesting settings; reads whether squash merging is configured.
2. Exhausts the applicable branch-rule listing using fixed local pagination.
3. Reads every referenced ruleset through the bound repository endpoint, including
   inherited sets. It requires matching identity/source, active branch enforcement,
   and the same projected rules in the listing and detail response.
4. Reads classic branch protection when accessible. An inaccessible or absent
   classic record grants no positive evidence. Authentication failures, throttles,
   malformed responses, changed catalogs and incomplete listings retain errors.

The reader bounds active rules to 1,024 and rulesets to 64. It rejects duplicate
rule identities, oversized collections and incompatible shapes. Unknown rule kinds
remain bounded opaque kinds and establish no protection. Arbitrary provider links
are never followed. Provider titles, ruleset names, URLs and raw response bodies
are not retained. Requests use the existing authenticated client, redirect policy,
per-request deadline and response-size bound. Callers must also bound the whole
collection operation and revalidate observations before acting on them.

The [GitHub rules API](https://docs.github.com/en/rest/repos/rules?apiVersion=2026-03-10)
returns applicable active rules from repository and higher levels; evaluate and
disabled sets are excluded. Ruleset bypass actors may be omitted for the caller.
Only an explicitly returned empty list establishes no bypass; an omitted list is
unknown. A null or malformed list is rejected. Classic protection reads require
repository Administration read permission according to the
[protected-branch API](https://docs.github.com/en/rest/branches/branch-protection?apiVersion=2026-03-10).
This implementation does not broaden installation-token permissions or edit any
repository settings. Actual visibility must be checked with the pilot credential.

## Independent protection witnesses

The application assessment reports six separate constraints:

| Constraint | Positive evidence |
|---|---|
| Pull request required | A required-PR rule with no bypass, or administrator-enforced classic protection with explicitly empty PR bypass allowances. |
| Site check bound to the App | The exact `specspace/review-policy` context with the configured numeric App identity in an enforced check requirement. An unbound/other-App check does not count. |
| Target up to date | A nonempty strict required-check requirement applying without bypass. It may be independent of the layer requiring the site check. |
| Only the configured App updates main | An update restriction whose complete bypass list contains only that App. An upstream fetch/merge exception cannot establish this constraint. |
| Force push blocked | An applicable no-bypass non-fast-forward restriction or explicit administrator-enforced classic prohibition. |
| Deletion blocked | An applicable no-bypass deletion restriction or explicit administrator-enforced classic prohibition. |

`fully_enforced()` requires all six witnesses. Squash configuration is reported
separately, including applicable per-ruleset merge-method restrictions. Hidden
bypass lists are reported even when independent known rules establish protection.
Additional restrictions cannot weaken a separate non-bypassable gate.

A common unsafe layout places the required check and the App update exception in
the same bypassable ruleset. That does not establish enforcement of the check on
the App's own merges. A supported layout separates the non-bypassable PR/check/
force/deletion gate from the App-only update restriction. Classic push restrictions
alone do not establish App-only writes: repository administrators retain push
access, as explained in GitHub's
[protected branch rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/about-protected-branches).

`PgGitHubSource` resolves this read capability through the existing verified bound
connection/cache. Repository UUID, remote, installation and default-branch changes
are checked before credentials are selected. The expected check-App ID is a
server configuration input, not proof of the signing credential's identity.

## Remaining integration

These are configuration observations, not durable authority or permission to
merge. The Admin verification operation/UI, stable resampling and publication
fences, credential-App identity verification, current main existence, exact
required-check results, site approval/readiness and serialized squash-merge
journaling/reconciliation still require implementation. No runtime endpoint yet
exposes this capability, and no native-enforcement claim is persisted. A real
GitHub/OIDC pilot must prove protection and visibility before production.

The remaining complete specification, including base updates, close/reopen,
rollback, delivery evidence, external comments, bundle import/export and operational
acceptance, remains in scope.
