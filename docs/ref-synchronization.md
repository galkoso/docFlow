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
leases retain their fences. Migration 041 adds explicit, actor-bound refresh
requests through the proposal page and its API, described below. Provider PR/comment synchronization,
repository-wide external-main scanning when no editable proposal exists, native
GitHub enforcement verification, stale UNKNOWN resolution, serialized merge and
real GitHub/OIDC acceptance remain open. Provider content still passes the existing
book/review validation paths before it can support a new review; an observation
event is not evidence of human approval or publication through the site.

Migration 042 adds a separate [PR lifecycle observer](pull-requests.md#durable-lifecycle-observation).
It shares repository wakes, manual request generations and connection cooldowns,
and records stable PR/draft/merge-reachability facts without changing proposal
workflow state itself. Migration 043 adds a separate
[provider workflow dispatcher](pull-requests.md#provider-workflow-and-provenance)
for current external close/merge transitions, persistent review blocks and explicit
provenance. Provider comment synchronization remains unfinished.

## Explicit refresh

The proposal page offers `רענון מ־Git` for editable proposals. It sends an empty
`POST /api/v1/proposals/{proposal}/ref-refresh`, authenticated by the current
session, CSRF protection, `X-Expected-Actor` and an `Idempotency-Key`. Current
organization members, including readers, may request observation; this grants no
Git write, review or merge authority. The route rejects payload fields and query
parameters instead of accepting client refs or a force flag.

Migration 041 stores an immutable receipt scoped to actor, proposal, organization
and repository connection version. The receipt, human audit and exact outbox event
commit together. An actor/key replay returns the original request before quota or
terminal-state checks, after rechecking current access. The same key cannot move
to another proposal. New requests are limited to ten per actor across organizations,
ten per proposal across actors, and sixty per organization per minute. Exact
retries and status reads do not consume admission quota.

Ref observation, webhook and explicit-refresh outbox evidence also retains its
original identity, scope, payload and creation time. Delivery may stamp `sent_at`
once; later rewrites or deletion of referenced events are rejected.

Admission returns 202 with a request ID and authorized status URL. It performs no
provider reads. `GET /api/v1/proposals/{proposal}/ref-refresh/{request}` rechecks
the initiating actor's current access and reads durable status only. A queued
generation becomes runnable through the existing ref poller; it cannot replace a
live lease, bypass provider cooldowns or resolve an UNKNOWN content mutation.
Claim admission captures the latest generation. Requests arriving during provider
IO remain pending after that attempt and coalesce into a follow-up observation.

Status distinguishes `QUEUED`, `RUNNING`, `DEFERRED`, `OBSERVED` and `SUPERSEDED`.
Expired attempts report queued until reclaimed. A completed observation watermark
prevents an observed receipt from becoming running again during later polls.
`OBSERVED` means an observation after this request finished; it does not assert
that refs are unchanged, stable, approved, merged or still current at a later read.
Connection changes and terminal proposal states supersede old requests. Normal
ref publication and review invalidation remain authoritative.

The browser retains one key after an uncertain POST and retries that exact request.
After acceptance it only polls the receipt, with a bounded polling window and a
manual status retry. It reloads proposal metadata after observation. Account or
proposal changes cancel pending reads/timers and discard the old intent; denied
status reads also purge displayed proposal metadata. A successful 202 is shown as
queued rather than completed. Physical keyboard, RTL and narrow-screen acceptance
remain part of the broader UI verification work.
