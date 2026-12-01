# Proposal ref synchronization

Migration 039 adds a server-owned poll journal and immutable observations for
editable proposals. The API starts one `ProposalRefSynchronizer`. It drains due
proposals and polls each completed observation again after five minutes; idle and
database-error loops wait two seconds. Closed, merging, merged and provisioning
proposals are excluded. An unresolved content mutation, including UNKNOWN, blocks
observation admission/publication. PR and check operations retain their own lanes
and can be made stale by a newly observed ref change; uncertainty is not resolved
or displaced by this observer.

The worker freezes the proposal version, recorded head/target, branch, repository
identity and connection version in a 90-second owner/attempt lease. Connections
are resolved from server configuration through `BoundProviderFactory`. Connection
and individual ref reads are each limited to ten seconds, the complete read phase
to 35 seconds, and an entire attempt to 60 seconds. No database transaction or row
lock spans provider IO. Existing connection cooldowns prevent reads, and throttles
from either ref are saved against the observed connection even if configuration
changes before acknowledgement.

Lease admission rechecks due/expired status in the conflict-update statement,
because a candidate query can race with another claimant's commit. Concurrent
pollers cannot replace an unexpired owner even when their earlier candidate
snapshots overlap.

Two observations of proposal head and main are collected. Equal complete pairs
can update the recorded head/target; `base_sha` is unchanged, so advancing main
still requires an explicit base update. The proposal detail's `base_outdated`
flag compares current main with the recorded base, including when the observer
has already recorded a newer target.

Missing refs retain their last known SHAs but invalidate active review. Moving
pairs also invalidate review and retry shortly without publishing a mixed pair.
An unavailable read does not mean a missing ref. If another verified sample proves
drift, an UNCONFIRMED observation invalidates review while preserving recorded
SHAs and the provider error/cooldown. Without verified negative evidence, an error
only schedules retry. The bounded four-element sample array encodes a SHA string
for a verified ref, null for verified absence and false for an unavailable or
unobserved read. Repeated identical missing/moving/unconfirmed states do not churn
proposal versions. Restoration requires a new context and cannot revive old
review. Unchanged complete refs preserve the version, snapshot and approvals.

Publication locks the proposal, checks the lease and current proposal/configuration
again, and refuses older attempts or concurrent edits. A server-owned repository
connection version advances on configuration changes, including edit-and-restore,
so matching strings alone cannot authorize an earlier read. Changed observations,
the proposal version/ref update, active-snapshot invalidation, an actor-free audit
and an exact outbox event commit together. Deferred database checks require those
associations; observations cannot be changed, deleted or truncated. Only SHAs,
bounded statuses and identities are stored, without document bodies or tokens.
An audit failure rolls back publication; an expired read lease permits safe retry.
Shutdown cancels in-flight reads without detached publication.

Recorded drift supplies negative local facts to the existing revocation dispatcher,
which reserves an exact-run failure through its permanent proof journal. The check
worker retains its provider-write fences and recovery behavior. This observer
never writes Git, approves content, updates the merge base or merges a proposal.

This stage covers ref observation for editable proposals. Migration 040 adds
[signed webhook intake](github-webhooks.md), which advances a repository wake
counter without trusting payload refs. Claim admission captures the counter;
events arriving during IO remain due after completion, while cooldowns and live
leases retain their fences. An explicit refresh command, provider PR/comment synchronization,
repository-wide external-main scanning when no editable proposal exists, native
GitHub enforcement verification, stale UNKNOWN resolution, serialized merge and
real GitHub/OIDC acceptance remain open. Provider content still passes the existing
book/review validation paths before it can support a new review; an observation
event is not evidence of human approval or publication through the site.
