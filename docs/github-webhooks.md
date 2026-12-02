# GitHub webhook intake

`POST /api/v1/webhooks/git/github` accepts GitHub App callbacks independently of
browser sessions. Configure `GITHUB_WEBHOOK_SECRET_REF` using the existing
`env:NAME` or absolute `file:/path` secret resolver and set the same secret in the
GitHub App webhook configuration. Keep the secret out of the callback URL, logs,
repository and frontend. Without this setting the route returns structured HTTP
503 and periodic ref synchronization continues. The startup log reports only a
configuration boolean, never the reference or secret.

Use an HTTPS callback URL ending in `/api/v1/webhooks/git/github`. Subscribe to
`push`, `create`, `delete`, `pull_request` and `repository`. Signed ping probes and
other event types are acknowledged without creating work. Installation lifecycle,
PR state/comment ingestion and external-main scanning without editable proposals
remain separate unfinished work. Receiving a PR event here does not apply its
reported state.

The verifier authenticates the exact original bytes using HMAC-SHA256 and
`X-Hub-Signature-256` before parsing a minimal envelope. It uses the MAC library's
constant-time verification and tests GitHub's published vector. Body identity is
never reconstructed by serializing JSON. This follows GitHub's
[signature validation guidance](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries).

The request supplies one canonical, non-nil UUID in `X-GitHub-Delivery` and one
event header. Registered connection identity comes from the signed body's numeric
repository/installation IDs, matched against server configuration. Unknown
bindings are ignored without retaining their payload. Event headers are hints;
supported repository events all schedule the same provider observation. A changed
header cannot supply a head, target, actor, organization, review result or PR state.

Migration 040 journals a receipt by delivery UUID with its body digest and current
registered targets. Exact retries are free and do not advance wake counters; reuse
with a different authenticated body returns 409. Concurrent acceptance serializes
the delivery and locks registered repositories in order. Scope, wake advancement,
system audit and exact outbox events commit together. Deferred guards reject orphan
receipts or incomplete targets, and receipt/target rows cannot be rewritten or
deleted. Only bounded metadata/digests are retained, not raw bodies or signatures.

The repository wake counter advances atomically at target insertion. Ref poll
admission captures it and compares it with the latest repository counter, so new
events bypass the normal five-minute schedule without replacing a live lease.
Events arriving during provider IO survive that attempt's completion and coalesce
into a follow-up observation. Provider cooldowns and unresolved content mutations
still block reads. The existing poller reads current refs; late or duplicate events
cannot roll a proposal back to a payload's SHA. Ref changes then follow the existing
review invalidation and exact-run check-revocation path.

The deployment proxy must preserve the original body/signature headers and allow
25MiB on this exact route; other API routes retain their existing body limits.
The route accepts at most 25MiB of actual, uncompressed JSON bytes and permits two
requests in flight per API process. Hashing/parsing run in the blocking pool; the
task retains the capacity permit through cancellation. An eight-second deadline
covers collection, validation and transactional acceptance, without provider IO.
New processable deliveries are limited to 600 per registered repository in ten
minutes. Exact retries remain available after that limit. Responses are 202 for
durable acceptance/replay, 204 for ignored authenticated events, 401 for bad MACs,
409 for conflicting delivery identity, 413 for size, 429 for quota and 503 for
configuration, capacity or database/deadline failure.

An acknowledgement means the observation hint is durably queued, not that Git or
review state has been applied. GitHub's
[webhook practices](https://docs.github.com/en/webhooks/using-webhooks/best-practices-for-using-webhooks)
describe prompt acknowledgement, delivery identity and redelivery. Periodic
observation remains the fallback for unavailable or missed callbacks. Real GitHub
delivery/secret setup, operational webhook receipt visibility and
retention, provider PR/comment synchronization, native enforcement and merge
recovery remain open alongside the full specification's other requirements.

The proposal page's [explicit refresh](ref-synchronization.md#explicit-refresh)
uses the same fenced observer when a user requests reconciliation without waiting
for a callback or the periodic schedule.
