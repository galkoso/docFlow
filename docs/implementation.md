# Implementation and acceptance ledger

Source of scope: `specification.he.md`, sections 1–26, including AC-01–20 and
all edge cases in section 22. The supplied requirements remain authoritative.

## Stage 0 — foundations and feasibility

- [x] Preserve the original specification without changes.
- [x] Angular strict standalone application and Rust workspace; locked dependencies.
- [x] Local PostgreSQL and private S3-compatible object storage in Compose (development only).
- [x] Separately selectable API/worker process roles; default `all` preserves local combined operation.
- [x] Editor feasibility: Hebrew, tables, images, stable IDs, protected unsupported blocks.
  The browser editor round-trips six repository fixtures plus a synthetic Hebrew/GFM
  fixture through server-generated editor models; tests cover tables, private image
  paths, stable and nested IDs, and protected HTML. Unsupported blocks remain inert
  and cannot be deleted through rich transactions. Browser IME/RTL and visual layout
  acceptance remain open.
- [ ] GitHub App feasibility against a live installation: atomic commits, branches,
  PRs and required-check configuration. Provider contract and deterministic/mock
  execution paths are implemented, but live installation acceptance remains open.
- [x] 20MiB book search including content outside the rendered DOM at the API layer.
  Release-mode authenticated HTTP acceptance indexed 20 MiB across 1,000 documents,
  returned 8,000 literal matches to six concurrent readers, and verified warm
  requests did not fetch Git content. Indexing took 2.864 s; p95 was 80 ms for
  search, 116 ms for no-match search, 34 ms for chapter fetch and 53 ms for book
  metadata. Browser rendering and remote provider latency remain separate checks.

Development uses synthetic fixtures and the specification's default decisions.
Production identity, GitHub installation and hosting must be configured before
real data is connected (DEC-01–15); this does not block local implementation.

## Stage 1 — knowledge source and branches

- [x] Local OIDC sessions, server resource authorization, organizations and roles.
  PostgreSQL HTTP acceptance completes login/callback through a synthetic
  discovery/JWKS/token provider, provisions the Reader profile, and proves callback
  state replay cannot mint another session. Real identity-provider configuration
  and physical browser login acceptance remain open.
- [x] Git provider contract and GitHub App implementation (live installation
  acceptance remains open).
- [x] PostgreSQL schema, migrations, operation journal, audit and outbox. Core and
  feature migrations plus lease-fenced worker journals are implemented and covered
  by PostgreSQL suites; production backup/restore and operational acceptance remain
  open in Stage 4.
- [x] Commit-pinned catalog, continuous book and historical views (AC-01); ordered
  catalog, lazy chapter reads, pinned history and proposal-book UI are implemented.
  Browser rendering and the full six-file physical acceptance walkthrough remain
  open under AC-18/Stage 4.
- [x] Full-snapshot literal search, normalization and UTF-16 source maps (AC-02).
  The reader now enforces FIND-08's 200-character limit by Unicode code point at
  input time, matching the API limit while treating supplementary characters as
  one character. A focused boundary test covers BMP and supplementary characters;
  engine/API/client and 20MiB authenticated HTTP load evidence are recorded above;
  browser rendering and large-visible-hit performance remain open.
- [x] Proposal list/create/workspace, branch validation and idempotency (AC-03).
  Authenticated creation, idempotent provisioning, paged listing, detail and
  continuous proposal-book routes are implemented; live GitHub and browser
  acceptance remain distinct gates.

## Stage 2 — editing and review

- [x] Rich editor, source preservation, buffers and dirty-navigation handling
  (AC-04,13). The route integrates protected-source editing, exact recovery buffers,
  actor isolation, guarded navigation and verified Git saves; browser IME/RTL and
  narrow-screen behavior remain open.
- [x] Atomic commits with expected head/version and no-op detection. The save
  journal fences writes, validates the complete book and reconciles uncertain
  provider outcomes before publishing the new head.
- [x] Raw/readable diff, snapshot discussions and outdated anchors (AC-14).
  Private and shared snapshot views, stable anchors and outdated status are wired;
  physical keyboard/layout acceptance remains open.
- [x] Independent qualified reviewers and approval invalidation (AC-05,10,19).
  Durable domain-qualified decisions, current-authority checks and stale-snapshot
  invalidation are implemented. Each READY snapshot freezes the required section
  and file units; reviewers record separate visits and explicit approvals against
  the exact fingerprint, while regular APPROVE decisions require complete current
  unit coverage in stored readiness and merge admission. APPROVE_ALL is an explicit
  separate snapshot override and does not fabricate unit approvals.
- [x] Complete mandatory section-level review coverage and connect it to final
  review readiness (AC-05, section 10). PostgreSQL-backed coverage is consumed by
  both stored readiness and required-check admission; visits alone do not approve.
- [x] Maintainer-only, durable expected-head base refresh with pinned Base/Ours/Theirs
  conflict stages (AC-11, MERGE-07; conflict inspection is complete).
- [x] User conflict-resolution commit, reference validation and fresh approval cycle
  (MERGE-08): resolve through the proposal editor's normal validated save, then
  retry base refresh to merge non-conflicting main changes.
- [x] PR/check integration and durable, gated merge worker (AC-05,12).
- [ ] End-to-end serialized competing-merge acceptance (AC-05).
- PostgreSQL lock coverage now verifies a duplicate repository-lock acquisition is
  rejected while the first unresolved merge retains its lock and journal. A second,
  distinct proposal in that repository now goes through merge admission and returns
  `Busy` before provider reads or reservation; no second operation, job or intent is
  created, and the original UNKNOWN intent, MERGING proposal and lock remain intact.
  Provider workflow execution for two admitted competing proposals remains unverified.
- [x] AC-12 provider-timeout recovery: retry reconciles the existing merge commit,
  completes the merge journal, and schedules indexing without a second Merge.
- [x] Close/reopen with durable actor/reason history, branch retention, exact-head
  reopening and a fresh review cycle (AC-15).
- [x] Inverse restoration proposal reservation and uncertain-commit recovery (AC-15 partial).
  Inverse restoration now reserves a new proposal and durably journals branch/commit
  phases. Started commits are never repeated; uncertain outcomes remain UNKNOWN.
  Exhausted uncertain commits now have an admin-only, idempotent recovery route with
  an audited eight-attempt observation window; the recorded write marker continues
-  to prohibit a second commit. The PostgreSQL integration test now reconciles a real
  journaled merge, reserves its inverse, records `BRANCH_STARTED`, `BRANCH_READY` and
  `COMMIT_STARTED` under a live fence, fails into `UNKNOWN`, and verifies admin
  requeue, exact replay, the audited eight-attempt extension and observation-only
  continuation without another commit marker. Separate tests cover the admin gate
  and missing-job rejection.
- [x] External provider ref events refresh current heads and invalidate stale approvals (AC-16).
  PostgreSQL coverage changes the branch and main SHAs, verifies proposal version and
  review snapshot invalidation, then dispatches failure for the exact old check. A
  duplicate delivery is replayed without another poll. A distinct older push event
  only wakes a fresh provider sample; it cannot apply the event's old `after` SHA or
  rewind the synchronized proposal refs.
- [x] Restoration provider synchronization (AC-15): the worker pins current main,
  verifies the source merge is reachable, creates and rereads the exact branch,
  rechecks its head before writing, reconciles uncertain commits by operation
  receipt, verifies the resulting tree and branch reachability, and completes the
  durable journal only after provider evidence matches.
- [ ] End-to-end provider recovery drills for restoration, including branch/commit
  races and crash boundaries (AC-15); current PostgreSQL acceptance exercises the
  durable journal recovery path, while these provider workflow scenarios remain
  unverified.
- [x] Durable PLANNED/IMPLEMENTED/RELEASED decisions with domain-qualified
  Product/Development reviewer attestations, HTTPS evidence references, replay
  protection, audit/outbox and stale-snapshot invalidation (AC-20 partial).
- [x] Verify linked Development PRs against the repository-bound GitHub provider,
  requiring a merged lifecycle record and merge-commit reachability from current
  main; replay remains database-idempotent without another provider read (AC-20
  partial).
- [x] AC-20 negative acceptance: provider-open PRs and merged PRs whose merge
  commit is not reachable from current main are rejected before status changes;
  a URL naming a different repository is rejected even when the PR number matches.
- [x] Resolve cross-repository Development PR links only to provider-verified,
  registered repositories in the same organization and GitHub App installation;
  use that repository's bound provider for PR lifecycle and main ancestry (AC-20
  partial; delivery acceptance remains).
- [x] Admin settings flow registers Development repositories after GitHub App
  verification and active Admin recheck; collision checks and audit are durable.
- [ ] Complete release/deployment acceptance across organizational policy
  variants (AC-20).
- [ ] Keyboard, RTL, narrow-screen and state-isolation verification (AC-18).
  Partial local browser observation: the Angular app renders its Hebrew/RTL
  shell and an explicit sign-in-required state at a 1512×827 browser window.
  The local API reports that authentication is not configured, so protected
  create/search/review/reply flows cannot be reached. A 320px viewport and
  physical keyboard traversal remain unverified; Chrome was on another desktop
  Space, and the computer-use tool refused keyboard input without bringing it
  forward.

## Stage 3 — external AI bundles

- [x] Versioned export instructions, manifests, full/restricted context and retention (AC-07 partial).
- [x] Admin-controlled external export policy; disabling export advances the organization
  policy version and blocks new exports, renewals, downloads, staged imports and worker
  completion (SEC-06/AC-17 partial; internal hosting and production policy choice remain).
- [x] Component coverage for bounded ZIP decoding and result planning: traversal,
  symlink, duplicate/case-colliding and unsupported entries, high compression ratio,
  entry-count limit, unlisted files and decomposed Unicode paths outside NFC are
  rejected; complete catalog reorder and overlapping edits are rejected or surfaced
  (AC-17/E-S15 partial; end-to-end acceptance remains open).
- [x] PostgreSQL coverage confirms disabled policy blocks preview/reservation and fences
  already-running export workers before authorization or bundle publication.
- [x] AC-17 named negative acceptance: zip-slip, symlink, duplicate entries,
  high-compression ZIP bomb, policy-file entry, cross-organization bundle and a
  mismatched exported source hash are rejected before Git apply operations. The
  authenticated route matrix also rejects decomposed Unicode paths, and asserts
  malformed archives create no import sessions, apply jobs or import outbox events.
- [ ] Complete the remaining private staging and schema/path/hash/ID/catalog/link
  matrix for section 13. The authenticated API tests cover these existing cases:
  A valid READY export bundle now traverses the authenticated upload and preview
  routes using an in-memory private object store and a pinned Git snapshot; the
  preview returns the expected document update and durable staging evidence is
  recorded. Unsupported schema and an undeclared document return
  `UNSUPPORTED_RESULT_SCHEMA` and `IMPORT_FILE_EXTRA`; the schema error also names
  supported version `1.0` and directs the user to the exported schema. A structurally valid result
  with a bad source SHA returns `IMPORT_HASH_MISMATCH`. All three are rejected
  before creating an import session. Unit coverage also confirms unknown fields in
  `result.json` and change operations are rejected rather than silently ignored.
  The authenticated upload route rejects an unknown top-level `changes.json` field
  as `INVALID_IMPORT_RESULT` before creating a session, operation, job or outbox event.
  Results with a different `bundle_id` or `export_head_sha` return
  `INVALID_IMPORT_IDENTITY` before session creation.
  The result summary must contain non-whitespace text and stay within its 10,000
  character limit; invalid summaries map to the result-schema error.
  Planner regression tests reject duplicate document actions and case-insensitive
  destination-path collisions before a plan can be staged; the planner also rejects
  aggregate payloads above 10 MiB, individual Markdown files above 2 MiB and more
  than 50 result files. Planner validation also rejects duplicate or malformed IDs and
  paths in server-owned live/exported snapshots, case-insensitive catalog collisions,
  and any result whose rename source overlaps another action's source or destination.
  Focused planner regression tests cover duplicate snapshot identities and rename
  collisions; application Clippy passes.
  A missing declared file is staged with a
  durable `IMPORT_FILE_MISSING` finding and its path. A Markdown document whose
  embedded ID differs from its declared action returns `INVALID_IMPORT_DOCUMENT`
  before staging. An existing document ID paired with a path outside its exported
  catalog binding returns `INVALID_IMPORT_PATH` before staging or creating a Git
  operation. A `.github/workflows` import target returns `PATH_FORBIDDEN`; route
  assertions confirm it creates neither an import session nor a Git apply operation.
  An otherwise valid
  staged update with a missing cross-document target remains selectable in the
  preview; apply revalidates the selected final tree and returns
  `IMPORT_VALIDATION_FAILED` with the blocker code, severity and path before
  creating a Git operation or moving the branch head. The proposal page displays
  those findings and clears them when the selection changes, so the user can
  deselect the responsible action or upload a corrected result. A missing
  declared file returns a `NEEDS_REPAIR` preview with its
  durable code/path finding and no apply actions; the Angular proposal page renders
  the repair report and suppresses apply. Uploading a corrected result from the same
  bundle creates a new import session linked to the repairable session; its findings
  are empty and its preview is READY with the expected actions. The focused
  PostgreSQL AI import route suite passes (3 tests).
  Session reads and apply admission also require the source bundle to remain READY
  and unexpired and the organization export policy/version to remain current; a
  revoked bundle or disabled policy therefore cannot reuse an old staged session.
  Apply rechecks the current branch head, complete selected catalog and internal
  document/section references before creating the Git operation. PostgreSQL coverage
  verifies a selected action with a broken cross-document link returns the blocking
  finding without an operation or branch movement. The residual work is a complete
  matrix for rarer catalog/identity/link combinations and full browser flow review.
- API staging-route coverage verifies malformed/truncated ZIP, ZIP-slip,
  case-insensitive duplicate names, decomposed Unicode paths, policy-file entries,
  nested ZIP payloads, encrypted entries, symlink entries and high compression
  ratio payloads return `INVALID_IMPORT_ARCHIVE` without creating import sessions,
  apply jobs or import outbox events. A valid result archive for a
  READY bundle belonging to another organization returns `NOT_FOUND` without
  staging; missing authentication and invalid CSRF are also rejected. These are
  route-level negative cases. Disabling external export policy also blocks replay
  of the previously applied bundle. The remaining AC-17 validation matrix is open.
- [x] Result preview, partial selections, product decisions and atomic apply (AC-08).
  The authenticated PostgreSQL route test now stages and previews a result with two
  document updates and a new chapter. It applies the first update and the create
  action while leaving the second update unselected, then verifies the new chapter
  and catalog entry are committed, the unselected document is unchanged, and main
  remains unchanged. The provider receipt/tree is checked and the proposal, audit,
  and outbox records finalize. A selected external question and a `decisions.md`
  suggestion are persisted with import-session provenance in the same finalize
  transaction; the source product question remains unchanged and the imported
  decision stays pending. Focused PostgreSQL AI-import route test passes.
- [x] Export-snapshot three-way merge, stale preview protection and dedupe (AC-09).
  The import planner now has a plan-level test proving a stale AI edit to one line
  preserves an independent live edit to another; overlapping same-line edits still
  produce a conflict. The API test now previews a stale AI edit and a concurrent
  edit to separate paragraphs of the same document and returns a READY merged
  preview containing both changes. It also advances the provider head after preview
  and confirms apply returns `IMPORT_HEAD_CHANGED` without creating a Git operation;
  restoring the pinned head allows the reviewed apply. Conflict details with
  base/current/proposed text are asserted through the authenticated conflict-preview
  HTTP response. Reposting the same result after apply returns the original session
  as a replay without a duplicate staged event.
- [x] Manual and external-model paths work within the same proposal (AC-06).
  The PostgreSQL integration scenario manually edits and commits before bundle
  reservation, exports that new head, applies AI and folder updates, manually
  edits and commits again, then configures independent qualified Product and
  Development reviewers and submits the same proposal for review. It verifies
  the proposal ID and branch remain stable, main is unchanged, and the review job
  is queued against the latest head/configuration/policy versions.
- [x] Folder upload alternative, repair report, expiry/revocation and download authorization.
  The authenticated folder endpoint accepts a folder-staged two-update result,
  creates a fresh READY session, returns its two-action preview, and applies both
  selected actions in one expected-head commit.
  An expired staged session is hidden from preview before cleanup; the cleanup journal then
  removes its private object and marks the session EXPIRED while retaining its
  durable record. The export download route rejects an unassigned same-organization
  Reader and a revoked policy before storage signing; authorized signed-link
  delivery now passes an opt-in integration path against local Garage: the API
  returns a 900-second SigV4 URL and fetching it returns the exact private archive
  bytes. PostgreSQL route coverage also ages a completed export, verifies download
  is denied, removes its private object, and checks the retained EXPIRED manifest,
  audit event and outbox event. The ordinary test run continues to use in-memory
  storage; the Garage-backed signed-link path is covered when
  `SPECSPACE_TEST_LIVE_OBJECT_STORAGE=1` and local S3 credentials are configured.

## Stage 4 — hardening and pilot

- [x] Frontend unit/component suite: 77 files and 854 tests pass with
  `npm test -- --watch=false`; keyboard, RTL and narrow-screen browser acceptance
  remains open under AC-18.
- [x] Rust workspace unit suites: 432 tests pass across all six crates. On this
  macOS host, generated test executables must be copied to `/tmp` and run there
  because the loader stalls on binaries in the Desktop workspace.
- [x] AI import/export PostgreSQL suites: all 6 `auth_postgres` tests (including
  three AI import cases) and all 8 infrastructure AI-bundle tests pass against the
  local Compose database, including staging/preview, invalid archives, policy
  revocation and replay.
- [x] AI result archive decoder boundary checks: all 6 decoder tests pass,
  including maximum and over-limit path depth/length, forged declared expanded
  entry size, compressed input above 50 MiB, excessive entries, high expansion
  ratio, symlink, duplicate names and non-NFC paths.
- [x] The app shell shows an offline/local-view notice and explicitly says saves
  are not considered complete without network connectivity (E-S16).
- [ ] Complete section 23 technical tests and section 22 edge-case coverage.
- [ ] Load measurements: the 20MiB / 1,000-document authenticated HTTP and indexed
  search benchmarks passed with six concurrent readers. Six concurrent editor
  writes and large-diff responsiveness remain unmeasured.
- [ ] Failure drills: provider races/timeouts, crash recovery, outbox and webhook replay.
  Verified slices: saves reconcile a crash after the provider write without a
  duplicate write; review PR sync fences expired workers and reaps final-attempt
  crashes while preserving whether a provider write started; webhook PostgreSQL
  acceptance covers concurrent identical deliveries, changed-payload conflicts,
  target reconfiguration, audit rollback/retry and one durable wake; restoration
  tests exercise UNKNOWN after `COMMIT_STARTED`, audited admin recovery, and
  observation-only retry. Full live-provider race/timeout drills and broader
  worker/outbox crash-boundary acceptance remain open.
- [ ] Production backup/restore, retention, telemetry, resource quotas and deployment
  docs. A local Compose drill now verifies SHA-256 manifests, a PostgreSQL custom
  dump and a quiesced Garage volume archive, then restores both into isolated
  containers/volumes and reads synthetic sentinels back. This demonstrates the
  development backup path only; production storage, encryption, retention, RPO/RTO
  and operational runbooks remain open.
- [ ] Security review: XSS, CSRF, resource access, archives, secrets and provider privileges.
- [ ] Human pilot with product, development and design reviewers.

## Evidence

Checkboxes represent verified work only.

- Local infrastructure: Compose starts PostgreSQL and Garage `v2.6.0` with
  loopback-only S3/admin ports, persistent data, and explicitly development-only
  credentials. The Garage health check passes; `BundleStorage` using the configured
  endpoint and secret references completed S3 PUT/GET/DELETE against it. This is a
  single-node development store, not production redundancy or backup evidence.
- Local backup/restore drill: `scripts/backup-restore-drill.sh` passed against the
  development Compose services. It created a custom-format PostgreSQL dump and
  consistent Garage volume archive, validated both hashes from the manifest,
  restored into a fresh PostgreSQL container and Garage volume, and compared
  synthetic database and S3 object sentinels byte-for-byte. Source sentinels and
  temporary restore resources were removed; the backup artifact was retained under
  `/tmp/specspace-backup-restore-drill-8` for this run. Production backup design,
  retention and recovery objectives remain unverified.
- Process roles: an isolated migrated database smoke run confirmed `api` serves
  liveness with zero workers, `worker` starts all 17 workers without an HTTP
  listener, and the default `all` role serves liveness while starting those workers.
- Split AI export groups now accept a shared coverage index bound to proposal, export
  head and ordered group membership. Preview and reservation pin the same rendered
  index; each related ZIP includes it as a manifest-hashed context file and in the
  combined reading aid. A frontend preview action supplies this index automatically.
  The coverage index does not create a durable linked-export-set record, so group
  exports remain separately reserved bundles.

- Rust domain foundation: `cargo test --workspace` passes three behavioral tests
  for branch validation, case-insensitive reservation keys and path traversal
  prevention. `cargo fmt` and `cargo clippy --workspace --all-targets -- -D warnings`
  pass. This establishes identifier rules only; Git/database uniqueness enforcement
  and resource authorization remain open.
- Angular foundation: production build and navigation accessibility unit check pass
  with strict TypeScript/templates. Four lazy routes, Hebrew/RTL shell and initial
  setup states are implemented. No connected book, authentication or proposal
  workflows are claimed by this check; the primary navigation now has its own
  accessible landmark name and a component test confirms its links are tabbable.
  Browser/narrow-screen verification is pending.
- Axum API foundation: liveness, database-unavailable readiness and structured 404
  tests pass. API binds to loopback by default, uses a bounded SQLx pool, disables
  response caching and shuts down on Ctrl+C. Readiness currently checks PostgreSQL
  only; provider/storage checks remain pending with their respective adapters.
- PostgreSQL core: six database integration tests pass for concurrent job leasing,
  lease fencing, expired-side-effect handling, append-only audit, case-insensitive
  branch reservations (including closed proposals), tenant foreign keys and
  operation idempotency uniqueness. Core migrations include memberships, teams,
  repositories, proposals, buffers, operations, jobs, outbox and webhook dedupe.
  Review/bundle/search persistence, authorization enforcement and the recovery
  reconciler are still pending; uniqueness alone is not an idempotent use case.
- Review/authorization domain: four additional behavioral tests pass for resource
  scope, role/assignment gates, author exclusion, independent product/development
  reviewers, revoked qualification, UI impact and head/target/policy invalidation.
  Content edits demote APPROVED and reject final-state writes. These pure rules
  still need API/persistence integration; merge readiness is not implemented yet.
- Search engine: four tests pass for literal matching, block boundaries,
  Hebrew marks/bidi, NFC, whitespace, grapheme-safe UTF-16 highlights, pagination
  and full-snapshot counts. A release benchmark on this local machine measured
  engine-only p95 **0.453s**, 20 samples, exactly 20,971,520 bytes / 1,000 synthetic
  documents. Reproduce with `cargo run --release -p specspace-document-engine
  --example find_benchmark`. This excludes Markdown extraction, database, HTTP and
  DOM loading and therefore does not complete AC-02 or the end-to-end latency gate.
- Markdown extraction: three additional tests pass for exact source retention,
  stable section IDs across heading renames, code/list/table text, independent
  search boundaries, hidden metadata/destinations and located validation findings.
  Raw HTML is reported rather than rendered. This is source preservation during
  parsing, not yet proof of rich-editor round-trip or full catalog/link validation.
- Catalog foundation: three additional tests pass for ordered composition,
  uncatalogued files, duplicate document/section identities and a six-document
  Hebrew/English fixture searched as one book. Fixture search finds four instances
  across four documents, including pointed Hebrew. This verifies engine composition;
  Git-backed loading, browser rendering and internal-link validation remain open.
- Path canonicalization additionally rejects non-NFC filenames; a decomposed
  Unicode path is covered by the traversal test, preventing ambiguous normalization
  from silently targeting another file. Archive-level duplicate detection is pending.
- GitHub read/write adapter: four local HTTP contract tests pass for verified ref
  creation, one expected-head mutation for multiple files, stale-head refusal,
  unknown-result handling without retries, immutable text reads, truncation rejection
  and rate-limit timing. Provider API contracts were checked against GitHub's
  [commit](https://docs.github.com/en/graphql/reference/commits) and
  [Git](https://docs.github.com/en/graphql/reference/git) references.
  Live installation authentication, PR/check enforcement, tree loading and merge
  capability remain open. Contract tests do not prove the live GitHub feasibility gate.
- GitHub App token issuer: two additional tests pass using an ephemeral RSA key,
  cryptographic JWT verification and a local token endpoint. JWTs use RS256,
  bounded lifetime/clock skew and repository-scoped permission requests. Expired
  installation tokens cannot construct a provider client. No private key fixture
  or raw token is exposed through Debug/Serialize. Secret-provider/API wiring and
  live installation verification remain pending.
- GitHub Actions verified both backend and frontend workflows successful for
  commit `e5aac93` (runs 43619202550 and 43619202546), including PostgreSQL tests.
- Snapshot transport: provider tree enumeration now includes uncatalogued files
  and rejects truncated trees. Truncated GraphQL text falls back to a pinned Git
  blob read with size/encoding/identity checks. Five HTTP transport tests plus the
  two App authentication tests pass. Live provider and book-service wiring remain open.
- Book application service: three tests pass for a complete commit-pinned book,
  catalog ordering, all-document search, malformed-chapter placeholders, orphan
  diagnostics and permission revocation before publication. A seventh PostgreSQL
  test verifies current membership/disabled-user/tenant checks. Parsing runs in a
  bounded blocking pool; declared and actual text-size limits are checked.
  The full Rust suite now passes **37 tests**, including seven PostgreSQL tests,
  and workspace Clippy passes with warnings denied. HTTP/UI wiring remains in progress.
- Server-session storage: two additional PostgreSQL tests pass for hashed bearer
  tokens, per-session CSRF secrets, expiry, logout isolation and immediate account
  disablement. OIDC flow/session tables are migrated in tests. Callback/session
  integration and cookie/CSRF checks are covered in the authentication HTTP stage.
- Login-flow persistence: a tenth PostgreSQL test verifies browser binding,
  concurrent single-use state consumption and expiry. An incorrect binding cannot
  consume another browser's valid flow. Callback integration consumes these records
  before token exchange and session issuance; replay rejection is covered below.
- OIDC identity verification: two tests pass against a local discovery/JWKS/token
  server with an ephemeral RSA key. Authorization Code + S256 PKCE succeeds;
  invalid signature, issuer, audience, nonce, expiry and access-token hash fail.
  Production requires HTTPS, local HTTP is loopback-only, redirects/retries are
  disabled and fresh JWKS are loaded per login operation. This module returns
  verified issuer/subject only; the HTTP callback and session integration is covered
  below with a synthetic provider.
- Authentication HTTP stage: login/callback/profile/logout are wired to the OIDC
  verifier, single-use flow store and hashed sessions. Two unit checks verify
  host-scoped Secure/HttpOnly/SameSite cookies and duplicate-cookie refusal. Two
  PostgreSQL HTTP checks verify session-derived identity (ignoring injected roles),
  Origin+CSRF enforcement and logout isolation. An additional end-to-end PostgreSQL
  check exercises PKCE authorization, callback signature validation, browser-bound
  state consumption, session cookie issuance, Reader `/me` profile, and replay
  rejection through a synthetic provider. Real identity-provider configuration,
  physical browser login and frontend sign-in remain open.
- API contract: Rust derives now generate `docs/openapi.json` for all current
  endpoints, profile capabilities and structured errors. Backend CI regenerates
  and compares the artifact. `/me` returns capabilities derived from current
  memberships; reader HTTP tests prove merge/admin capabilities remain false.
  The public auth-status endpoint reports whether login is configured. Future
  product endpoints and their request/response schemas remain to be implemented.
- Angular API types are generated from the Rust OpenAPI artifact. The generator
  requires TypeScript 5 while Angular 22 requires 6, so `tools/api-client` has its
  own pinned dependency tree and lockfile. Frontend CI regenerates the types and
  checks for drift. No peer-dependency override or Angular downgrade is used.
- Frontend session controls: production build and all five Angular tests pass.
  Tests cover unconfigured login, anonymous versus failed requests, failed logout,
  duplicate submission and cancellation of stale identity reads after logout.
  The UI uses generated response types and Angular's cookie/CSRF HTTP support.
  A live local proxy check returns JSON auth status (200), unauthenticated profile
  (401) and database readiness (200), rather than a fallback HTML page. Full browser
  sign-in and visual/accessibility verification remain pending.
- Historical-read foundation: GitHub commit metadata validates the requested SHA
  and normalizes commit dates to UTC. Ancestry checks reject divergent commits;
  eight provider tests now pass. A read-only live compare of two docFlow commits
  confirmed page 2 retains ancestry metadata without file patches, including when
  that page has no commits. This is transport evidence, not a live App permission gate.
- Pinned reader service: five application tests pass. Arbitrary branch commits
  cannot be loaded as main history; verified main snapshots carry Git commit dates.
  A four-snapshot, repository-keyed derived cache rechecks current authorization,
  bounds concurrent loads/search work and does not silently substitute a cached
  version when a current-main read fails. Durable indexing and worker integration
  remain open; cached data is disposable and Git remains authoritative.
- App connection scope: reusable App signing credentials produce installation-
  scoped clients only after GitHub repository metadata matches the configured
  numeric repository ID. Nine provider tests pass, including substituted metadata
  rejection. No token or private key is exposed through the connection interface.
- Server source configuration: secret references accept bounded `env:NAME` or
  absolute `file:/path` inputs, never URLs, and secret bytes are zeroized on drop.
  Repository IDs/installations come from DB records; short-lived connection caching
  is bounded and respects configuration changes/expiry. Three infrastructure unit
  tests and eleven PostgreSQL tests pass. Foreign repository IDs remain hidden
  before configuration lookup. API startup wiring is the next step.
- Reader transport data: search hits now have stable SHA-bound IDs and bounded
  grapheme-safe excerpts; parsed headings retain their levels for the table of
  contents. Eleven document-engine tests pass. The updated 20MiB / 1,000-document
  benchmark measured engine-only p95 **0.529s** over 20 samples on this machine.
  HTTP and browser latency are not included in that result.
- Book HTTP stage: repository discovery, ordered book metadata, per-document reads
  and full-snapshot search are now connected to current session/database access and
  server-configured GitHub App credentials. Three PostgreSQL HTTP scenarios prove
  cursor/commit isolation as main advances, cross-organization denial, account
  revocation against cached data, and explicit setup errors with no fixture fallback.
  API unit/integration checks and workspace Clippy pass. The OpenAPI contract and
  Angular types include these routes. Reader rendering, durable indexes, background
  jobs and live GitHub App validation remain open.
- Authenticated HTTP search load gate: the ignored release-mode API integration
  benchmark was executed locally against an isolated PostgreSQL database. It
  indexed and searched exactly 20,971,520 source bytes across 1,000 documents,
  with six authenticated concurrent readers and 8,000 matches. Indexing took
  2.926s; six-reader no-match HTTP p95 was 0.134s, first measured search was
  0.703s, warm search p95 was 0.080s, chapter p95 was 0.040s, and book metadata
  p95 was 0.054s. All benchmark assertions passed, including the 1s search,
  1.5s chapter and 2s metadata limits. This proves the authenticated API and
  PostgreSQL search path; it does not exercise browser rendering, assert a
  specific result in an unloaded DOM chapter, Git-provider latency, or six
  concurrent editors, so those broader Stage 0/4 gates remain open.
- Reader result navigation: an Angular component test now starts with a selected
  proposal snapshot and query, receives a hit for an initially unloaded chapter,
  fetches that chapter at the same SHA, and renders the active UTF-16 highlight.
  This closes the result-to-unloaded-chapter behavior gap; a browser-run 20MiB
  end-to-end measurement and six-editor load gate remain open. Reader controls
  now have visible keyboard focus and 44px minimum targets, and the existing
  component tests cover Ctrl+F, Enter-based navigation across initially unloaded
  chapters, Escape and focus restoration. Browser keyboard traversal and 320px
  rendering remain unverified.
- Reader render contract: three additional document-engine tests prove canonical
  visible-text/UTF-16 parity across formatting, tables, code and nested lists;
  raw HTML becomes located placeholders and unsafe link/image destinations are
  omitted. Rendering has explicit depth/event limits and only canonical hashed
  PNG/JPEG/WebP asset references are accepted. All fourteen engine tests and
  workspace Clippy pass. HTTP delivery, Angular rendering and asset byte serving
  are the next integration steps; no visual acceptance is claimed yet.
- Canonical render delivery: document responses now include typed render events
  and explicit render errors. Rendering/JSON encoding runs in a bounded blocking
  pool, followed by a fresh permission check. Render-limit findings also prevent
  a misleading search-ready state. API/PostgreSQL tests verify event delivery and
  indexed text offsets, while application tests and workspace Clippy pass.
  Angular native rendering and authorized image bytes remain to be connected.
- Browser verification attempt: the Browser runtime reported no available browser
  and discovery returned an empty list. Desktop/320px visual verification remains
  open; the Angular development server starts successfully on loopback port 4200.
- Native Angular render stage: a bounded event tree produces semantic headings,
  lists, tables, code, links and task markers through Angular templates. Text is
  interpolated, raw HTML remains a located notice, and no image URL is fetched.
  Four renderer tests verify native table structure, executable-content rejection,
  cross-format UTF-16 highlights including Hebrew niqqud/emoji, and malformed/deep
  input failures. Production build and all nine frontend tests pass. Reader page
  wiring, catalog links, table alignment and authorized image delivery remain open.
- Connected reader checkpoint: repository discovery now opens the real ordered
  book, shows its commit/update metadata and source findings, and loads chapters
  using that exact SHA. A continuous document surface and section TOC replace the
  placeholder. Stable catalog links preserve repository/commit/document/section;
  source images still show an explicit unavailable placeholder. Private book state
  is component-scoped and cancelled/reset on account/version changes or denied
  chapter access. Five additional HTTP/DOM tests cover pinned requests, duplicate
  loads, stale responses, explicit inaccessible repositories, section-only route
  changes and logout with an outstanding chapter request. Build and fourteen
  frontend tests pass. Automatic viewport loading/eviction, full find controls,
  image delivery and visual desktop/mobile verification remain open.
- Bounded viewport reader: nearby chapters load through IntersectionObserver with
  at most two concurrent requests and eight retained document responses. Chapters
  outside the viewport are evicted while measured heights preserve their place in
  the continuous book; TOC targets take priority. Observers disconnect on teardown.
  Tests exercise request/cache limits, height retention, observer lifecycle and
  GFM table alignment. Production build and all sixteen frontend tests pass.
  Real-browser scroll/320px checks and worst-case large-chapter DOM performance
  remain open; no browser performance acceptance is claimed.
- Direct search positioning: the find API accepts a zero-based start_at as an
  alternative to its snapshot/query-bound cursor and returns the page's starting
  position. Conflicting cursor/position inputs fail explicitly after authorization.
  PostgreSQL HTTP coverage verifies last-result seeking against the old snapshot
  after main advances, stable match identity and conflicting-input rejection.
  API tests and workspace Clippy pass. This enables bounded backward wrap-around;
  the Angular find controller and all-visible-result highlighting remain open.
- Paged find controls: the reader now supports Ctrl/Cmd+F, Escape, Enter,
  Shift+Enter and arrow navigation, accessible full-snapshot counts and wrap
  announcements. Queries debounce for 200ms, cancel superseded requests, bind all
  pages to one commit and retain only three pages. Navigating to a match loads its
  chapter before scrolling; retained results are highlighted across formatted text.
  Five controller tests plus reader shortcut coverage prove cancellation, direct
  backward wrap, cache limits, denied access, version mismatch and code-point query
  limits. Production build and twenty-one frontend tests pass.
  FIND-05 remains partial: matches outside retained result pages are not yet marked
  even when their chapters are visible. All-visible highlighting, result-context
  navigation, durable indexing, large-hit/large-chapter browser performance and
  the six-user p95 target remain open; this checkpoint is not search acceptance.
- Binary provider stage: GitProvider now exposes explicitly bounded, commit-pinned
  raw blob reads. GitHub resolves the requested commit/path to an immutable blob,
  validates metadata size before the REST fetch, then verifies returned identity,
  encoding and decoded size. Binary data is not coerced through UTF-8. The new
  provider test covers non-UTF-8 bytes, size bounds and mismatched blob identity;
  all ten adapter tests and workspace Clippy pass. Image validation and serving
  are separate next steps; no public asset path is exposed by this checkpoint.
- Image display validation stage: canonical content-hashed PNG/JPEG/WebP inputs
  are checked against their bytes and actual codec, decoded under dimension/pixel
  and allocation limits, oriented from EXIF and resized to at most 2048px per side.
  A fresh PNG encoder copies pixels only, omitting source EXIF/ICC metadata; output
  writes are bounded to 16MiB. Three media tests verify supported formats, hash/
  extension mismatch, disallowed content, byte/dimension limits, resizing and a
  synthetic private EXIF marker's removal while preserving orientation. All
  seventeen engine tests and workspace Clippy pass. Decoder allocation limits are
  best-effort in the codec library; strict dimensions/pixel checks also apply.
  Reference: https://docs.rs/image/0.25.10/image/struct.Limits.html . The HTTP proxy
  and UI integration remain the next checkpoint; upload/original retention policy
  is still part of the later proposal/media workflow.
- Authorized image delivery: a session-protected, commit-required asset endpoint
  proves main-history provenance, validates canonical asset paths after repository
  authorization, bounds fetch/decode concurrency to two and rechecks current access
  after creating display pixels. Responses are PNG-only, no-store and nosniff;
  original bytes/provider URLs are never exposed. Missing blobs return 404, invalid
  content 422 and oversized assets 413 with limits. PostgreSQL HTTP coverage proves
  cross-organization denial before provider reads, unauthenticated denial, history
  isolation, old-SHA reads after main advances, corrupt/oversized/missing assets and
  revocation during processing. The Angular renderer generates only same-origin,
  SHA-pinned asset URLs, lazy-loads them and offers a retry notice on errors.
  The old synthetic PNG had an invalid IDAT CRC: the strict decoder rejected it.
  Its CRC and SHA-256 filename/references were repaired, with a fixture decode
  regression check. Full workspace tests, Clippy, production build and twenty-two
  frontend tests pass; OpenAPI and generated client types include the image route.
  Real-browser image/layout verification, upload validation/retention policy and
  pre-merge media/link checks remain open; FILE-01–04 are not fully accepted yet.
- Find focus correction: opening find remembers the initiating focus target;
  closing it restores that target without scrolling, with the main-content region
  as fallback. Focus references are dropped on account/version reset and after
  restoration. Reader DOM coverage now verifies shortcut opening, external-field
  exclusion, Escape closing and focus return. The production build and all
  twenty-two frontend tests pass. Browser discovery was retried after image
  integration and still returned no connected browser; visual gates remain open.
- Canonical visible-highlight engine: viewport intervals now select highlight
  ranges from the same normalized whole-block scan and stable identity function
  used by global find. Formatting/viewport boundaries cannot change matching.
  Requests are limited to 64 windows and 32,768 UTF-16 units; results are bounded,
  ordered and deduplicated across overlapping windows. Three new tests verify a
  match beyond result 1,500 against paged identity, Hebrew/emoji/whitespace/literal
  parity, semantic boundaries and work limits. All twenty-one engine tests and
  workspace Clippy pass. HTTP delivery and viewport rendering are the next steps;
  FIND-05 remains open until those layers are connected and verified.
- Authorized visible-highlight transport: a commit-required document endpoint
  accepts bounded base64url MatchWindow lists, uses the complete document's
  canonical blocks in a bounded processing pool and rechecks access before
  returning ranges. It shares global search readiness and never mixes versions.
  PostgreSQL coverage proves paged/visible identity, old/new commit isolation,
  access checks before malformed windows/provider reads, invalid document/window
  failures, limits and revocation. API/application tests and workspace Clippy pass.
  The OpenAPI contract describes windows and compact ranges. Viewport integration
  and browser performance/visual checks remain open.
- Viewport highlight controller: a disposable Angular controller batches at most
  32 text windows per request, keeps one request outstanding per rendered chapter,
  cancels on query/version changes, rejects mismatched ranges and retains at most
  128 offscreen windows in addition to currently visible ones. Text leaves split
  at grapheme boundaries into 1,024 UTF-16 windows; even a very large grapheme uses
  a bounded request interval while preserving its original display text. Five new
  tests prove batching, cancellation, cache eviction, mismatch/denial handling,
  empty-query clearing and Unicode-safe chunking. Build and all twenty-seven
  frontend tests pass. Renderer observation and visual mark integration follow.
- Visible mark integration: native text leaves are now observed as grapheme-safe
  windows. The renderer requests canonical ranges for all nearby text independently
  of retained navigation pages, merges stable IDs, and marks cross-format matches
  without re-normalizing text in JavaScript. Line-break matches have addressable,
  visible marks too. Parts are computed once per range/tree change rather than
  rescanning every text leaf on active-selection changes. Query clearing removes
  marks; denied highlight access clears the reader, and observation/request state
  is disposed with each chapter. A DOM/HTTP regression verifies nonpaged Hebrew
  matches across bold text, active styling, query clearing and observer teardown;
  another verifies line-break targets. Build and twenty-nine frontend tests pass.
  FIND-05's retained-page highlighting gap is implemented across engine/API/UI.
  Real-browser visual/scroll acceptance, dense-document DOM performance, durable
  indexes and the six-user p95 target remain open; full search acceptance is not
  claimed from DOM tests alone.
- Persistable canonical index text: normalized blocks now have a versioned compact
  source-map format with checksums, structural/allocation validation and explicit
  corruption failures. Grapheme mappings use regular runs with delta/varint storage;
  persisted matching shares direct-search match identities and excerpt construction.
  Four new tests cover pagination/Unicode parity, 256 deterministic mixed-Unicode
  cases, compact regular runs, candidate book order and corrupted/versioned data.
  All twenty-five engine tests and workspace Clippy pass.
  The release indexed benchmark (20MiB, 1,000 documents, six concurrent readers,
  120 samples) measured 0.005s engine p95, 0.512s construction and 23,200,000 bytes
  of encoded maps on this machine. This excludes PostgreSQL, HTTP and browser work
  and does not prove the complete performance gate. Run with `cargo run --release
  -p specspace-document-engine --example find_benchmark -- --indexed`.
  PostgreSQL persistence, worker scheduling and runtime use are still pending.
- PostgreSQL derived-index schema: snapshots now bind repository/SHA/normalizer
  version to a scoped job, readiness metadata and a complete ordered block set.
  Text payloads deduplicate only within an organization/version; their normalized
  text, original text and source maps are immutable. A READY transition validates
  contiguous ordering, counts and byte totals; block writes take a parent lock so
  publication cannot race a partial write. READY blocks/snapshot metadata cannot
  mutate; deleting a derived snapshot cascades its references for safe rebuilding.
  Three PostgreSQL scenarios prove atomic/immutable/rebuildable publication,
  organization/version isolation and concurrent publication fencing. Migration
  applied locally; all workspace tests and Clippy pass. The snapshot publisher,
  query store, index worker and runtime readiness wiring are still pending.
- Durable snapshot publisher/query store: prepared index snapshots bind source
  hashes, document order and complete canonical blocks before a database write.
  Authorized enqueue is idempotent per repository/SHA/version. Index-only leases
  support heartbeat, bounded expired-lease recovery and terminal malformed/exhausted
  jobs; generic Git-operation leasing excludes index jobs and never reclaims their
  unrelated side effects. Publication fences the current owner and pending job,
  verifies immutable shared payload reuse byte-for-byte, and commits READY plus
  job success together. Conflicting payloads roll back without a readiness marker.
  PostgreSQL literal `strpos` selects candidates from one repeatable-read snapshot;
  restored canonical maps produce counts/pages/identities with a 128MiB, 4,096-entry
  disposable payload cache and fresh ACL checks before/after each read. Allocation
  accounting includes buffer capacities. Four added PostgreSQL scenarios verify
  literal/Unicode parity, pinned old/new pages, sharing, revoked/foreign access,
  idempotent enqueue, heartbeat/stale-owner fencing, rollback and job termination.
  Two application tests cover prepared source identity and rejected incomplete data.
  All workspace tests and Clippy pass. The long-running indexing worker, retries,
  indexed highlights, runtime HTTP routing and DB/HTTP performance gates remain
  pending; the reader still uses its existing computation path at this checkpoint.
- PostgreSQL performance regression and bounded-memory fix: a manual release test
  now builds an exact 20MiB source book with 1,000 distinct chapters, publishes it
  into an isolated database and runs 120 varied-query reads across six distinct
  active users. Its initial cold read exposed a ~70s candidate-selection delay.
  Snapshot-key materialization plus a lateral exact-payload lookup removed repeated
  large-text predicate work without materializing the large strings themselves.
  Dense decoded maps also exceeded the intended cache working set; maps now retain
  their compact persisted bytes plus sparse checkpoints and a current-run cursor.
  The existing SSM1 format, checksums, canonical ranges and match identities remain
  compatible. A format/working-set regression test covers this representation.
  The final local run measured build 0.795s, publication 1.518s, cold store read
  0.872s and warm store p95 0.554s; encoded maps totaled 23,078,000 bytes. A traced
  follow-up read fetched zero payloads. The cache remains bounded at 128MiB.
  The manual test enforces cold-read <2s and warm-store p95 <1s; it is ignored by
  ordinary unit runs and was executed explicitly with `cargo test --release -p
  specspace-infrastructure --features postgres-tests --test search_postgres
  indexed_store_six_reader_20mib_benchmark -- --ignored --nocapture` and DATABASE_URL.
  Full workspace tests and Clippy pass. These are store-only feasibility results;
  worker/runtime wiring, HTTP timing and browser acceptance remain open.
- Durable indexing worker: a scoped Git source checks repository/organization
  identity, reuses only the approved reader cache and otherwise loads a pinned
  main-history book through the existing provider boundary. Reader seeding still
  requires fresh browser ACL checks on every later read. Workers claim index-only
  leases, heartbeat every 15s, bound job duration, classify transient/permanent
  errors and honor provider retry delays. Failure/requeue updates are lease-fenced
  and atomic with snapshot state; retries stop at the job's attempt limit.
  Shutdown cancels in-flight read/build work and leaves its lease recoverable.
  Four PostgreSQL scenarios prove delayed retry, terminal source errors, scoped
  cache reuse and shutdown/restart with exactly one publication. All eleven
  non-performance index scenarios and workspace Clippy pass. API startup, indexed
  reader routing and client readiness polling remain the next integration layer.

- API index-worker lifecycle: application state now shares one configured Git
  source and approved reader cache with durable indexing. API startup validates
  a 30–3600 second job timeout (900 default), starts exactly two workers, and
  cancels both on SIGINT, SIGTERM or server exit. Leases remain recoverable after
  cancellation. API unit/PostgreSQL integration tests and workspace Clippy pass.
  Search endpoints still use the prior computation path in this commit; durable
  query routing and client readiness polling follow separately.

- Persisted main-history proof: the reader can reopen an approved pinned SHA
  after cache loss without depending on a later main ref still containing it.
  Proof requires the exact repository/SHA/normalizer READY snapshot and a
  successful INDEX_SNAPSHOT job in the same organization. READY content from a
  proposal job is insufficient, including for durable find queries. Actual Git
  metadata/content validation and current browser ACL checks still apply. API
  sources share this proof with the reader. New cold-reader and PostgreSQL tests
  cover historical reads, unknown commits, revoked users and proposal exclusion.
  Full backend tests and Clippy pass (12 durable-index scenarios; the separate
  release performance benchmark remains intentionally ignored in ordinary runs).

- Durable reader query routing: opening a structurally valid book idempotently
  queues its pinned index; find reads complete persisted snapshots with current
  ACL checks. A first direct search proves main history and queues missing work.
  Pending work returns retryable 409 with job/SHA and Retry-After: 2; terminal
  failures remain explicit and never become zero results. Invalid books keep
  their existing readable findings and structural search error. Visible highlights
  retain the canonical bounded renderer path while full-book navigation uses SQL.
  Six API/PostgreSQL scenarios pass, including pending ticket reuse, publication,
  search after process/cache loss without a Git round-trip, foreign scope denial,
  and failed new snapshots alongside a working older version. API tests and
  workspace Clippy pass. Client polling is the next stage.

- Reader index readiness: find now recognizes retryable pending-index responses
  only for the selected SHA, shows preparation status and keeps the match count
  unknown. It polls every 2s in a visible tab / 10s while hidden, with one request
  at a time and at most 90 automatic retries. Query/version/access changes and
  disposal cancel work; terminal failures stop polling. A bounded-wait message
  offers explicit retry after that limit. Canonical visible highlights continue
  to work independently during preparation. Three new client scenarios cover
  pending-to-ready, background timing, cancellation, terminal/mismatched state
  and the retry bound. Angular production build and all 32 tests pass. Browser
  visual acceptance and end-to-end HTTP performance remain open.

- Authenticated HTTP performance gate and fix: a real loopback Axum test uses
  six distinct server sessions, PostgreSQL, a ten-connection pool, the actual
  reader/worker/renderer, exactly 20MiB in 1,000 chapters and 8,000 matches.
  Distinct visible payloads must exceed 19MiB so fixture deduplication cannot
  hide database work. The initial valid workload failed at 1.875s search p95;
  phase timings showed repeated SQL text scans and processing-slot queueing.
  Search now reads immutable ordered references, matches verified cached
  payloads in Rust and fetches only uncached matching payloads through scoped
  SQL lookups in the same repeatable-read transaction. The 128MiB / 4,096-entry
  cache and fresh ACL/provenance checks remain enforced. A new PostgreSQL test
  compares successive disjoint queries, literal metacharacters, nonmatches and
  paging against direct canonical search. Full backend tests and Clippy pass.
  Explicit release HTTP measurement: fresh no-match p95 0.112s, first positive
  query 0.655s, warm search p95 0.079s, chapter HTTP p95 0.035s and metadata HTTP
  p95 0.047s, with 120 samples per route and no warm Git content fetches. The
  earlier store-only benchmark also passes: cold 0.680s, warm p95 0.054s.
  Reproduction commands and scope are recorded in docs/reader-performance.md.
  In-app Browser still reports no available browsers; visual/accessibility
  acceptance and browser-visible navigation/first-content timing remain open.

- Proposal creation intent: typed, deny-unknown-field input validates Hebrew
  plain-text metadata, the immutable change/ branch, main-only source SHA,
  initial navigation mode, UI-impact reason and bounded typed HTTPS links.
  Idempotency keys are validated separately; a deterministic SHA-256 request
  fingerprint includes all intent and resolves an omitted owner to the actor.
  Two new application tests verify invalid-field reports, key limits, default
  owner equivalence and intent changes. Application/infrastructure tests and
  workspace Clippy pass. This is the creation model; API and Git provisioning
  are not exposed by this commit.

- Atomic proposal reservation: an additive migration records initial navigation
  mode and typed links, and enforces one CREATE journal/job per proposal.
  PgProposals rechecks active actor/owner eligibility and same-organization team
  scope, serializes idempotency keys and atomically writes PROVISIONING identity,
  permanent case-folded branch reservation, CREATE operation, queued provisioning
  job, audit and outbox event. Same-intent replay returns the original ticket;
  changed intent conflicts without additional work. No provider call occurs
  inside the transaction and no Git success is implied by reservation. Three
  PostgreSQL scenarios prove concurrent replay, collision rollback, permanent
  reservation after closure and scope/revocation checks. Application and all
  infrastructure tests, API compatibility tests and workspace Clippy pass; the
  migration is applied locally. Provisioning execution, API endpoints and UI
  remain the next layer.

- Provider mutation readback: an accepted branch creation followed by a failed
  ref read now reports an uncertain result rather than a safe-to-retry failure.
  Uncertain readbacks retain any provider Retry-After delay, including Commit
  verification, so reconciliation cannot retry earlier than the provider allows.
  A provider HTTP test proves one accepted create, a delayed uncertain result
  after rate-limited verification, and later observation of the existing ref.
  All eleven provider tests and workspace Clippy pass.

- Proposal provisioning journal and worker: CREATE jobs have an independent
  lease protocol, excluded from generic leasing. A short fenced transaction
  records the mutation boundary before provider I/O. Expired preflight work may
  restart; a started/uncertain operation can only observe its reserved ref.
  A matching ref completes atomically as DRAFT with identical base/head/target,
  a successful operation/job, audit and outbox event. Existing refs in fresh
  work are rejected, and divergent/absent uncertain refs are never rewritten.
  Attempts, heartbeat, timeout, delayed retry and terminal recovery status are
  explicit. Actor/owner/team eligibility is checked before mutation and before
  publishing; stale workers cannot settle work after lease loss. Job intent
  binds repository remote and installation identity, preventing retargeting
  after reconfiguration. No DB transaction spans a provider call. Fourteen
  PostgreSQL scenarios cover reservation, phase recovery, rate limits before
  and after writes, shutdown after accepted creation, missing/divergent refs,
  moved main, existing branches, revocation, malformed payloads, exhaustion and
  configuration changes. Full backend tests and workspace Clippy pass; the
  added configuration/terminal-state cases pass in the final focused run.
  API startup now runs one provisioning worker alongside two index workers;
  its 30–3600s timeout defaults to 120s and uses the same graceful shutdown.
  HTTP creation/list/job endpoints and the proposal UI remain the next stage.

- Proposal creation and job HTTP API: POST /api/v1/proposals now authenticates
  the current session, verifies same-origin CSRF, validates a single idempotency
  key and bounded typed JSON, checks create permission before provider access,
  returns an existing ticket before consulting mutable Git refs, and verifies
  the displayed main SHA and absent destination before atomic reservation.
  SOURCE_MOVED is an explicit 409 with expected/actual SHAs; changing the request
  under an existing key conflicts. A 202 returns the proposal/operation/job IDs
  and Location, without implying that Git creation has finished. GET /jobs/:id
  resolves organization/repository access through linked proposal or index
  records, exposes real phases and verified creation results, and never returns
  internal payloads or provider configuration. Unknown operations remain visibly
  in reconciliation, including while queued for delayed observation. Six new
  HTTP/PostgreSQL scenarios cover concurrent replay, source movement, validation,
  CSRF/roles/foreign scope/revocation, accepted-to-ready and uncertain recovery,
  plus index-job phase and scope. Full backend tests and Clippy pass. Shared
  creation models have optional OpenAPI support; the exported contract and
  generated TypeScript types are updated, and Angular builds successfully.
  Proposal browsing/detail/context endpoints and the creation UI follow next.

- Proposal browsing/detail APIs: scoped GET /proposals supports literal title/ref
  search, status/team/owner/repository filters and bounded keyset pagination.
  Cursors bind actor, filters, limit and exact timestamp/UUID order; foreign
  repositories are hidden. GET /proposals/:id exposes recorded versions, metadata,
  current capabilities and separate live Git observations. Missing/moved refs,
  provider failures and outdated targets do not overwrite recorded head/base or
  change workflow state; scope and capabilities reload after provider awaits.
  GET /proposals/options provides bounded current repository/team/eligible-owner
  choices without provider configuration. Equal base/head gives exact zero
  change counts; other counts remain unknown until the diff stage computes them.
  Three new HTTP scenarios cover tied-timestamp pagination, cursor/filter/actor
  mismatch, literal metacharacters, scope, collaborator permissions, provider
  changes, closed branches, revocation and eligible choices. All nine proposal
  API scenarios, the remaining API tests and workspace Clippy pass. OpenAPI and
  generated client types are updated; proposal list/detail UI follows separately.

- Connected proposal list and metadata workspace: the RTL list replaces the
  static placeholder with authorized server data, URL-restored literal search,
  state/repository/team/owner selectors, bounded cursor navigation, exact zero
  counts where known, explicit unknown counts and separate loading/error/empty
  states. Detail URLs restore identity, recorded branch/target/versions, metadata,
  links, source-version navigation and live synchronization notices. Pending
  provisioning polls scoped jobs every 2s / 10s in hidden tabs, stops on terminal
  outcomes or 90 retries, and reloads verified metadata after success. Private
  state and pending requests/timers are disposed on identity, route and access
  changes. A pending server detail keeps its original coherent metadata snapshot
  when no provider call is needed, avoiding a mixed provisioning/ready response.
  Six state tests and a URL/identity component test cover cancellation, failures,
  private-data clearing, polling success/termination/bounds and mismatched IDs.
  Angular build and all 39 client tests pass; nine proposal API tests and Clippy
  pass after the consistency guard. The in-app Browser still lists no browsers,
  so rendered visual/accessibility acceptance remains open. The creation form,
  proposal content reader/editor and editing/review operations are not complete
  in this commit and remain part of the full implementation.

- Exact creation previews: authenticated/CSRF-protected POST /proposals/context
  idempotently reserves a number from the proposal sequence and records the
  server-read main SHA for 30 minutes. Preparation creates no proposal, Git ref
  or job. Optional creation_context_id binds final creation to the same actor,
  repository, source and provider identity; one transaction consumes its exact
  number. Concurrent consumers cannot reuse it, while ordinary creation still
  shares the sequence safely. A composite FK binds context/number/author/scope.
  Expired, consumed or changed contexts fail explicitly; replay of an already
  accepted creation still returns its original ticket after expiry. Legacy
  requests omit the new field from canonical serialization, with a byte-level
  compatibility test preserving existing idempotency fingerprints. Three new
  PostgreSQL scenarios and one HTTP scenario cover allocation/consumption races,
  scope/source/configuration/expiry and source-move/replay behavior. Application,
  infrastructure and API tests pass; Clippy passes and migration 005 is applied
  locally. OpenAPI/client types are updated. The form UI follows in a separate
  commit.

- Proposal creation UI: /changes/new now prepares an exact numbered main-source
  preview, suggests an ASCII branch with a Hebrew-title fallback, preserves
  custom branches, captures owner/team/mode/UI-impact reasoning and typed HTTPS
  links, and submits through the existing idempotent CREATE API. Both the book
  and proposal list expose a creation action using repository-specific server
  capabilities. Source movement requires explicit preparation and a new click;
  text remains intact. Uncertain requests freeze their original body/key and
  are retried unchanged, with an explicit choice before abandoning them. Local
  human-entered recovery data remains only in memory for the same identity and
  is purged for a different identity; nothing resubmits on login. Navigation and
  unload guards protect unsent input, and an accepted ticket opens its pending
  proposal without claiming Git completion. Refreshed eligibility never silently
  replaces a previously chosen owner/team. Field errors have labels/associations;
  missing repository/team and authentication states remain explicit. Seven new
  client scenarios cover preview/branch behavior, unchanged retries, source
  movement, identity isolation, preparation retry keys, response mismatch and
  owner fidelity. Angular production build and all 46 client tests pass. The
  repository capability API is covered for Reader/Contributor; API tests and
  workspace Clippy pass. Browser visual/accessibility acceptance remains open.
  Proposal content reading/editing, review and the AI bundle workflow are still
  required subsequent stages of the full specification.

- Provisioning source metadata: new reservations persist the selected base and
  target SHA immediately, while head remains absent until Git is verified.
  Pending records from earlier versions read their immutable source from the
  CREATE journal. Integration assertions cover persisted values, legacy pending
  records, no provider reads during provisioning and the eventual verified head.
  All 17 infrastructure and 10 API proposal scenarios pass; workspace Clippy
  passes. This preserves source-version visibility without claiming completion.

- Private proposal reader API: proposal-scoped specification, document, literal
  find, visible-highlight and raster-display routes read the recorded head or a
  proven ancestor. They preserve closed/missing-ref history, reject arbitrary
  commits and return an explicit preparation conflict before a verified head
  exists. Current membership and recorded scope are checked before reads, after
  waits and before publishing CPU/provider results, including cache hits. A
  separate four-snapshot cache never feeds approved-book provenance or indexing;
  proposal search computes the complete pinned snapshot without enqueueing main
  jobs. Three HTTP/PostgreSQL scenarios cover cross-proposal cursor boundaries,
  private/main isolation, pinned content/history, changed anchors, pending/closed
  states, membership loss and image-read revocation. Full workspace tests and
  Clippy pass; OpenAPI and generated client types include all five routes.
  The continuous proposal UI follows separately. Proposal search performance at
  the maximum book size is not yet measured; the approved-book benchmark remains
  separate evidence.
  Unique OpenAPI operation IDs have a regression assertion after generated
  client compilation exposed a naming collision. Angular build and all 46
  existing frontend tests pass against the regenerated contract.

- Continuous proposal UI: /changes/:id/book reuses the bounded chapter reader
  through proposal-scoped endpoints and is linked from verified proposal detail.
  Number, title, branch, target and selected SHA remain visible; the page clearly
  identifies proposal content and closed/merged history. Internal document/section
  links preserve proposal identity and SHA. Search, visible highlights and hashed
  image derivatives use the same private scope; switching proposals at an equal
  repository/SHA cancels pending requests and clears derived data. Unknown access,
  unverified heads and inconsistent metadata produce explicit errors, with no
  approved-book fallback. Five new frontend scenarios cover chapter cancellation,
  pending/mismatched metadata, same-SHA search/highlight isolation and route/label/
  link/logout behavior, alongside private image-path assertions. Production build
  and all 51 frontend tests pass. CI for the preceding API commit is green in both
  workflows. In-app Browser availability was checked again and remains empty;
  rendered visual/accessibility acceptance is still open. Editing, draft recovery,
  atomic commits and subsequent review/import/merge stages remain required.

- User-private recovery backend: GET lists only the current user's metadata or
  retrieves one document's exact unfinished source; PUT uses an immutable save ID
  and expected buffer version, preserving accepted retries and rejecting other
  tabs' stale saves. Recovery remains independent of Git and records its claimed
  base alongside the current proposal head/version for comparison. Closed/merged
  proposals retain recovery storage for current authorized editors; revocation
  stops writes, while current members can read/discard their own existing buffers.
  Even administrators cannot read another user's buffers through these routes.
  Versioned DELETE protects recreated buffers from delayed discard requests.
  Migration 006 adds a global non-repeating version sequence, save fingerprints,
  timestamps and storage constraints. A configurable DRAFT_RETENTION_DAYS policy
  is returned in context; absent policy disables writes. Expired/shortened-policy
  content is hidden immediately and a bounded background task purges it. Per-user
  proposal quotas are 20MiB / 1,000 documents, each at most 2MiB. DB lock/statement
  waits are bounded; audit contains references/results without document content.
  Two application validation tests and seven HTTP/PostgreSQL scenarios cover
  byte preservation, privacy, concurrent saves, replay/mismatch, stale/final heads,
  current ACL, retention/cleanup, discard recreation, both quotas and CSRF. Full
  backend regression tests passed before the discard addition; the final API
  suite and workspace Clippy pass afterward. OpenAPI and client types are updated.
  Migration 006 is applied locally; Angular production build and all 51 existing
  frontend tests pass against the generated contract.
  The rich editor, recovery prompts/autosave UI and verified Git commits remain
  subsequent work; this backend does not satisfy the complete editing criterion.

- Durable expiry correction: a regression reproduced an expired buffer becoming
  visible under a longer policy before cleanup. Reads/saves now persist shorter
  expiry, and startup applies the configured cap to unread buffers before serving
  traffic. Increasing or removing retention cannot extend those recorded expiry
  times. Cleanup also applies the cap before its deletion batch. The regression
  and a new startup/unread-buffer scenario pass alongside all eight recovery API
  scenarios; workspace Clippy passes. A configured recovery policy now requires
  PostgreSQL availability at startup, documented in README. No content, buffer
  versions or migration checksums are rewritten by expiry maintenance.

- Editor source boundary: document-engine now exposes a bounded lossless block
  model and assembler. Retained blocks preserve raw Markdown, unknown YAML,
  heading markers, code fences, link definitions and image paths. Unsupported
  source becomes protected atoms; rich edits cannot silently replace/delete it.
  Full ordered requests require explicit block and section deletions, enforce
  source-hash identity, preserve renamed/moved heading IDs, reject duplicate IDs
  including nested headings, and reparse to detect consumed neighbor boundaries.
  Removed IDs are returned for the later repository reference validator. Eight
  engine scenarios cover the six repository fixtures, all supported block kinds,
  nested IDs, protected source, partial/stale/duplicate requests, moves/deletions,
  UTF-8/Hebrew preservation and the 10,000-block/2MiB limits. This is the server
  source-preservation foundation; rich browser editing, repository reference
  validation and atomic Git persistence remain required. The protocol and its
  limits are recorded in editor-source-model.md.
  All 34 document-engine tests and workspace Clippy pass.

- Editor model/preview API: proposal/document-scoped GET returns exact source
  blocks plus current identity/version/capabilities; pinned historical or closed
  models are readonly. CSRF-protected POST validates current edit assignment and
  head/proposal/document versions, assembles explicit changes and returns raw
  draft source, SHA-256, inert rendering, findings and removed IDs. It rechecks
  access after provider/CPU waits and never invents a Git snapshot for preview.
  Five HTTP/PostgreSQL scenarios cover unchanged/changed source, protected HTML,
  assignment grant/revocation, Reader/closed/historical behavior, cross-org scope,
  stale hashes/versions, CSRF and permission loss during provider awaits. They
  also reject catalog/front-matter document identity mismatch before editing.
  assert proposal head/version and operation journal remain unchanged by preview.
  Browser rich editing, source repair for malformed documents, recovery autosave
  integration and atomic Git saves remain required subsequent work.
  Full backend regression checks passed before the identity guard; all five
  editor scenarios and Clippy pass afterward. OpenAPI/client types are updated;
  Angular production build and all 51 frontend tests pass.

- Browser rich-document core: pinned ProseMirror/Markdown dependencies and typed
  editor/recovery API methods support the source model. The schema handles
  CommonMark, simple GFM tables/alignment/escaped pipes, strike, task states and
  nested stable heading markers; known schema DOM and private image URLs remain
  inert. Unrepresentable/non-round-trippable source is protected. Retained nodes
  preserve original bytes; changed nodes emit explicit edits/deletions. Identity
  normalization preserves originals when copied before their source, gives new
  headings fresh IDs and clears duplicate source keys on split. Protected source
  cannot disappear in rich transactions. Undo/redo restores original Markdown.
  A deterministic Rust fixture exporter and backend CI drift check connect
  browser tests to actual server models/canonical edits. Six new client scenarios
  cover seven fixture documents, no-op/changed/undo/redo source, identity, protected
  deletion, GFM details and inert DOM/private images. Tests caught and fixed an
  attribute mutation in semantic comparison; the comparison now builds fresh
  objects. Production build and all 57 client tests pass; fixture regeneration
  matches and workspace Clippy passes. Page/toolbar, session recovery/autosave,
  source repair and Git commits remain required; this core is not a complete
  user-facing editor yet. Browser rendering/IME/RTL acceptance remains open.

- Rich editor component: standalone controls now drive ProseMirror formatting,
  H1–H4/code blocks, lists/tasks/quotes, simple table insertion/row/column actions,
  links, image descriptions and Undo/Redo. Heading level changes retain each
  selected block's ID, including nested headings. Source atoms use inert details/
  text views. HTML paste conversion is announced; unsupported complex-table paste
  falls back to text and protected-source paste is blocked explicitly. Permission
  changes preserve the local document while transaction guards reject readonly
  mutations, including keyboard history. Link/image fields can be flushed by the
  future page save boundary and remain available if permissions change. Four new
  component scenarios exercise actual editor DOM/commands, nested identity,
  undo/redo, permission changes, invalid links, inert protected source and simple
  table shape changes. Geometry is mocked in jsdom; these are not browser layout,
  RTL/IME or accessibility acceptance. Production build and all 61 frontend tests
  pass. This reusable component is not yet connected to a proposal route;
  page/session/recovery integration, source repair and Git save remain required.

- Authorized source/recovery preview: source GET returns exact pinned bytes and
  syntax/model diagnostics even for invalid front matter or mismatched catalog
  identity. It permits repair while restricting paths to catalogued docs/*.md;
  broken catalog entries cannot expose other repository files. Source POST binds
  complete user-entered Markdown to its original SHA-256 and proposal version,
  returning inert rendering, findings and an optional rich model. Unfinished
  recovery source remains intact. Assigned editors can compare closed/historical
  bases with editing disabled; no Git, buffer or review write occurs. Access is
  rechecked after provider/CPU waits. Both preview paths bound returned findings
  at 1,000 with truthful totals/truncation, and removed-ID comparisons are nullable
  when parsing fails. Four additional HTTP/PostgreSQL scenarios cover repair,
  unfinished/mismatched input, historical/closed comparison, roles/CSRF/stale
  versions, foreign scope, provider-wait revocation, diagnostic bounds and an
  attempted catalog escape. Full backend checks passed before the nullable-ID
  refinement; the final API regression suite and workspace Clippy pass afterward.
  OpenAPI and typed source client methods are updated. Page/recovery integration
  and actual Git saves remain required subsequent work.
  The regenerated client builds and all 61 frontend tests pass.

- Recovery request identity: every private draft read/save/discard now requires
  the UUID captured with the editor intent in `X-Expected-Actor`. Authentication
  rejects malformed, duplicate or mismatched supplied headers across endpoints;
  cookies and current permissions remain the sole authority. Editor API methods
  take the captured actor explicitly, so a frozen retry cannot silently adopt a
  new account from shared cookies or refreshed profile state. A PostgreSQL HTTP
  scenario exercises all three recovery verbs with missing/invalid/duplicate/
  foreign actor bindings, checks no buffer or audit write, and confirms correctly
  bound requests work. All nine recovery scenarios, workspace Clippy, and all
  62 frontend tests pass. OpenAPI and generated client document the required
  recovery header. Editor page/autosave integration remains subsequent work.
  The full backend workspace regression suite and Angular production build pass.

- Recovery autosave controller: component-owned memory binds every buffer and
  immutable save intent to actor/proposal/document/base. Two idle seconds queue
  one write; newer typing waits for its acknowledgement and returned CAS version.
  Twenty-second timeouts, interrupted requests, service errors and invalid
  acknowledgements retain the exact original request for explicit retry only.
  Later conflicts cannot erase earlier uncertainty. Reads never replace local
  input or acknowledge unknown writes. Existing/changed buffers require an
  explicit restore/local choice; adopting another base is a separate action.
  Same-actor session recovery rechecks context without automatic resend; account
  changes or successful logout purge source, remote data and frozen requests.
  Policy/permissions, byte bounds, Undo back to Git source, and closed-branch
  recovery remain explicit. Twelve HTTP-controller scenarios pass; the frontend
  suite passed all 74 tests before page integration. This controller does not
  create Git commits; editor route integration follows as a separate stage.

- Proposal editor route: chapter/section links open an actor/document/SHA-scoped
  rich or full-source editor, diagnostics and inert server previews. The page
  connects the two-second autosave controller, explicit recovery comparisons,
  different-base adoption, manual exact-intent retries and local recovery files.
  It truthfully distinguishes uncommitted source from server recovery and Git.
  Reads/previews validate identity/base/version and discard stale results.
  Session refresh hides private content, retains the same user's rich history
  and unfinished link/image fields, then rechecks current source and permissions.
  Fresh view/permission closures replace old ones on reattachment. Account
  changes and successful logout clear all private state. Logout guards and
  document/base navigation guards protect unsaved work, including when Angular
  reuses the route; section-only navigation retains the same buffer. Rich
  serialization failures hold Markdown autosave; download includes actual node
  state, protected source model, selection and unfinished fields as explicitly
  uncommitted JSON. Thirteen recovery-controller, eight page/router and session
  guard scenarios are covered; production build and all 84 frontend tests pass.
  Tests use jsdom with mocked text geometry. Browser discovery still returns no
  connected browser, so layout/RTL/IME/accessibility acceptance is not claimed.
  Atomic Git saving, incoming-reference blockers, review submission and the
  remaining full-specification workflow are still required.

- Git save recovery evidence: the provider can now read exact commit parents,
  tree, bounded message and timestamp, checking all returned object identities
  and rejecting malformed/oversized evidence. An operation matcher requires the
  exact single parent and one final server-owned actor/operation trailer block;
  ambiguous/forged fields, extra lines and nil identities fail. The adapter
  rejects reserved fields in user messages before any write. Existing metadata
  reads retain their smaller contract. Three additional scenarios cover trailer
  framing, malformed provider objects and injection rejection; all 14 adapter
  tests and workspace Clippy pass. Other test providers explicitly reject the
  new capability instead of fabricating evidence. `docs/commit-saves.md` records
  the boundary: identity matching alone cannot verify planned file contents,
  reachability or authorization. The actual save planner, durable journal/worker,
  authenticated API and editor Git-save interaction remain required next work.
  The full backend workspace regression suite also passes after this change.

- Candidate-book save validation: the document engine checks the complete new
  catalog and source set, global nested/empty heading identities, orphan markers,
  exact document/section ownership, incoming links from untouched chapters and
  referenced asset existence. URI decoding is strict, once only, and constrained
  to canonical repository paths. No external URL is fetched. Draft warnings keep
  protected source and missing alt visible; review/merge must apply stricter
  gates. Referenced images still require pinned hash/MIME/pixel verification by
  the eventual save worker. Diagnostic output retains 1,000 findings with full
  blocker/count/truncation metadata and bounded paths; internal identity/asset
  maps are not serialized. Catalog diagnostics stream instead of accumulating
  unbounded repeated findings. Tests exposed the parser's reference-expansion
  fallback; a bounded callback probe now blocks incomplete checks without
  narrowing first-definition-wins CommonMark semantics. Whole-book destination
  and definition-scan work are also bounded. Fifteen new engine scenarios cover
  actual six-document fixtures, cross-chapter deletions, URI attacks, diagnostic
  bounds, parser exhaustion and adversarial duplicate definitions. All 49 engine
  tests and workspace Clippy pass. Git save journaling, byte verification and
  publication remain separate required work.
  Full backend workspace regression checks pass; the editor contract fixture
  regenerates without drift.

- Existing-document save plans: an encapsulated intent binds actor/proposal/repo,
  expected head/version, message, exact base hashes and raw Markdown. Fingerprint
  hashing streams through a 64KiB buffer instead of allocating escaped payloads.
  Preparation resolves only catalogued docs, verifies original hashes, applies
  all changes together and validates the complete candidate book. Only changed
  files normalize to LF/NFC; unknown source/YAML remains intact, and raw or
  canonical no-ops produce no mutations. Input and normalized output both obey
  50-file/10MiB and 2MiB-file limits. Plans retain read-only scope/fingerprint,
  canonical source/hashes, normalization flags and nullable removed-ID evidence.
  Eleven new application scenarios cover atomic cross-document repair, no-ops,
  stale scope/hash checks, malformed/oversized input, normalization expansion,
  raw repair and exact hash bytes across buffered Unicode/escaping boundaries.
  Full backend tests passed before the plan accessor refinement; final application
  tests and workspace Clippy pass afterward. Worker authorization/provenance,
  referenced media verification, journal/reconciliation, API and editor Git-save
  integration remain required. These plans do not execute or claim Git saves.

- Durable proposal saves: migration 007 reserves one active Git mutation per
  proposal, immutable actor/provider/head/version-bound private intents and a
  source-free sealed manifest. A lease-fenced worker validates the pinned complete
  candidate, Git blob identities, modes and referenced media before one atomic
  write. No-ops leave Git/version/approval state unchanged. Started operations
  recover only through observation; exact content/tree/identity/reachability
  evidence is required before transactional publication, DRAFT reset and review
  invalidation outbox. Definite outcomes purge private input; unresolved UNKNOWN
  retains its reservation and private input pending operational resolution.
  Twenty new PostgreSQL scenarios cover concurrency/idempotency, revoked access,
  malformed jobs, immutable evidence, lease expiry, crash and database failure
  after Git, provider backoff during verification, forged evidence, external
  descendants and image bytes. Full backend tests and Clippy pass. Runtime starts
  one worker with a configurable timeout. Authenticated submission, editor Git
  interaction, formal review consumers, operational resolution/retention and real
  provider/browser acceptance remain subsequent work.

- Authenticated Git-save API: POST commits binds the captured actor, exact
  idempotency key and expected head/version to server-resolved repository scope.
  Accepted tickets claim queueing only. Exact retries survive head advancement
  and closure without creating another operation; fresh stale/closed work fails.
  GET jobs exposes actor-private typed outcomes and bounded diagnostics, requires
  current edit access and never includes raw source/provider configuration.
  Inconsistent success publications fail closed; UNKNOWN remains explicit.
  Intent hashing uses a bounded CPU slot. Six PostgreSQL HTTP scenarios and one
  Angular exact-retry identity scenario supplement the worker evidence. Full
  backend tests/Clippy, production Angular build and all 85 frontend tests pass.
  OpenAPI and generated types are updated. The editor Git control, local-edit
  rebasing after a verified save and broader review workflows remain open.

- Client Git-save lifecycle: a component-owned controller freezes the original
  actor/key/request, accepts one job, and observes without resending writes.
  Uncertain responses and exhausted UNKNOWN jobs keep the mutation pending;
  explicit exact retries, current-session recovery and private-state cleanup are
  covered. Bounded typed outcome checks include no-op/version/document identity
  invariants. Completed work stays pending until the editor installs a verified
  pinned baseline. Fourteen new controller scenarios pass (99 frontend tests
  total). Page controls, active-field flushing and preservation/rebasing of later
  edits remain the next integration stage.

- Editor Git saving: page controls flush active fields, submit captured source
  against exact head/version/hash, display bounded whole-book blockers and show
  SHA/time only for verified publication. A matching pinned read is required
  before advancing the local baseline; unavailable/mismatched reads keep the
  operation pending and fence new writes. Promotion retains later raw typing,
  rich history/fields and held unrepresentable state, with explicit canonical
  LF/NFC serialization after verification. Recovery keeps older frozen writes
  and CAS evidence across that base change. The actual router updates the commit
  URL without dropping local edits; other document/base transitions remain
  guarded behind an explicit Git-save, acknowledged recovery, local-download or
  cancel choice. The exit dialog receives keyboard focus, traps Tab and maps
  Escape to cancel. Eleven added page/router scenarios and three recovery scenarios pass
  (113 frontend tests); Angular production build passes. Dirty route exits now
  await an explicit Git save, acknowledged server-recovery copy, local recovery
  download, or cancel. Policy-disabled recovery is unavailable as an exit choice,
  while local download remains available. Save failures retain the editor and keep
  navigation blocked; route tests cover cancellation, keyboard trapping, policy
  denial and acknowledged recovery. The complete frontend suite passes 851 tests
  and the production build succeeds. Browser connection is
  unavailable, so visual/RTL/IME/accessibility and real-provider acceptance remain
  open. Multi-document dirty-buffer coordination, new-document/import workflows,
  diff, review, merge and operational reconciliation are still required.

- Diff foundations: the provider exposes an exact merge-base capability; GitHub
  validates returned graph identities/relationship metadata and avoids the
  first-page patch list. Ancestor checks share that boundary; other test providers
  reject unsupported merge-base work explicitly. A byte-preserving raw line
  engine returns complete before/after ranges and hashes. Exact line interning,
  a two-million-cell matrix budget, line limits and bounded output prevent
  adversarial alignment expansion; coarse fallback is explicit and loses no
  source. Four engine scenarios include exhaustive short-sequence comparison
  against a brute-force minimality oracle and full reconstruction/coordinates;
  one adapter scenario covers graph consistency and backoff. Pinned proposal
  application/API/UI, semantic/move/image/catalog comparison and review anchors
  remain required. `docs/diffs.md` records the implemented boundary and remaining
  workflow; this does not complete DIFF-01–08 or any review acceptance scenario.
  Full backend workspace tests and Clippy pass after these changes. OpenAPI and
  the cross-language editor fixture regenerate without drift.

- Comparison inventory preparation: immutable complete tree/source snapshots
  verify Git-framed blob identity, declared/actual bounds and path uniqueness.
  Unique actual document IDs pair rename-plus-edit; exact-path and unique-blob
  fallbacks record their evidence method. Metadata distinguishes content, mode
  and absolute catalog-position changes; all assets/other files remain visible.
  Malformed, orphaned and ambiguous source/catalogs retain raw changes plus
  bounded full-count diagnostics. Eight application scenarios cover these
  boundaries, determinism, quotas and mixed repositories. The blob helper is now
  shared with save verification. This pure planner grants no authority and does
  not fetch or serve content: authorization, merge-base/target capture, bounded
  loading, API/UI and semantic/review anchors remain required next work.
  Full backend workspace regressions passed before the final diagnostic/quota
  refinements; final application tests (32) and workspace Clippy pass afterward.
  OpenAPI and the cross-language editor fixture regenerate without drift.

- Authorized comparison loader: current server scope binds actor/org/proposal,
  repository configuration, recorded head/base and metadata version/state.
  Frozen numeric GitHub connections prevent reconfiguration from retargeting a
  read. The loader proves historical head/main selections, reads the merge-base
  and head snapshots, checks bounds before I/O and validates source on bounded
  CPU. Rechecks after provider/CPU work block revoked or changed context. Late
  ref movement is reported without mixing source; removal of selected main
  lineage fails closed. One load/timeout bounds work, and cancellation retains
  the CPU permit until work ends. Eight application and three PostgreSQL
  scenarios cover these boundaries. Runtime application state shares the actual
  configured GitHub source; no HTTP diff route is claimed yet. Paged serving,
  heavy-load jobs/cache, semantic views and review anchors remain next work.
  Full workspace regression tests passed before the final readiness refinement;
  final application tests (40), targeted PostgreSQL checks and workspace Clippy
  pass afterward. OpenAPI/editor fixtures have no drift; the restarted local API
  reports ready with the new loader initialized.

- Durable comparison jobs and pages: migration 008 freezes actor/proposal/provider
  context and read request identity, with exact-key replay and serialized admission
  limits. A lease-fenced worker rechecks current scope, honors backoff and atomically
  publishes metadata plus contiguous immutable file rows. Pending/ready/failed
  state and bounded progress remain explicit; stale owners and partial DB writes
  cannot expose READY. Every private page rechecks current access/binding and reads
  persisted metadata without Git, including after restart. No source bodies or
  binaries are stored, and this read work never reserves/mutates Git. Identity
  extraction now parses front matter without expanding Markdown bodies. Twelve
  PostgreSQL scenarios cover multi-batch/empty publication, crash rollback,
  idempotency/quotas, immutable evidence, access changes, backoff and restart
  paging. The runtime starts one comparison worker. HTTP routes, file-level raw/
  readable views, body caching and review workflows remain subsequent work.
  Full workspace regressions pass; the final lease-accessor refinement also
  passes all twelve new PostgreSQL scenarios and workspace Clippy. OpenAPI and
  editor fixtures regenerate without drift. Migration 008 applied locally and
  the restarted API reports ready with one comparison worker running.


- Authenticated comparison HTTP contract: captured actor/request identity queues
  derived reads, with canonical snapshot polling and immutable inventory pages.
  Every page and generic job pointer rechecks current private scope and provider
  binding. Historical summaries retain their original head/version alongside
  current proposal state and explicit change flags. Terminal failure stays
  explicit without a fake ready page. OpenAPI and an Angular typed client cover
  the contract without automatic retries. Six PostgreSQL HTTP scenarios and two
  client scenarios cover identity, replay/quotas, paging, revocation, configuration,
  historical closure and missing setup. File bodies, readable/raw diff UI, review
  anchors and remaining review/merge lifecycle are still required.
  Full backend workspace tests and Clippy pass; the frontend production build
  and all 115 tests pass. Both CI workflows for the preceding worker commit
  completed successfully. The new contract is generated from the server schema.


- Individual comparison text-file loading: private READY rows resolve frozen
  base/head paths and provider binding, without accepting browser paths/refs.
  Exact length, Git-framed blob ID and SHA-256 are verified before bounded raw
  alignment. Empty files and missing sides stay distinct; historical closed
  proposals retain their published pair. Rechecks after connection, each fetch,
  CPU and optional later rendering reject changed scope. Two loads and a fixed
  runtime 60-second deadline bound work; cancellation retains the CPU permit
  until it exits. Eight application and two PostgreSQL scenarios cover these
  boundaries, corruption, revocation, backoff and recovery. No source is persisted
  or serialized implicitly. Runtime configuration shares the frozen provider
  capability. File HTTP/windowing, body caching, readable/asset views, UI and
  review/merge workflows remain required.
  Full backend workspace tests and Clippy pass after this stage. Both CI
  workflows for the preceding HTTP contract commit also completed successfully.


- Bounded raw comparison windows: authenticated file routes use only private
  published file identities and verified pinned sources, rechecking access after
  off-executor materialization. Windows carry both digests, snapshot/content/file
  identities and full coordinates; 1–64KiB text and 128 segments bound responses.
  UTF-8-safe continuation keeps huge lines, empty files and coarse replacements
  fully reconstructable. A final common suffix can no longer overflow the
  alignment chunk cap. Six engine scenarios and four PostgreSQL HTTP scenarios
  cover exact reconstruction, invalid/ambiguous cursors, later head/closure,
  source corruption/revocation, pending/non-text states and provider backoff.
  OpenAPI and the typed Angular client expose the raw contract, with a frozen
  cursor/actor replay test. Source HTML remains JSON text, never rendered markup.
  Body caching, readable/media views, UI, anchors and remaining review/merge
  lifecycle are still required.
  Full backend workspace tests and Clippy pass, as do the frontend production
  build and all 116 tests. The editor fixture has no drift. The restarted API
  reports ready and the new route requires authentication. Both CI workflows
  for the preceding file-reader commit completed successfully.


- Private comparison payload caching: verified immutable source/alignment pairs
  share memory across windows, with 32 entries, a 32MiB accounted allocation
  budget, absolute five-minute eligibility and LRU eviction. Current private
  READY scope is resolved before every hit and rechecked afterward; frozen
  evidence includes actor/org/proposal/connection/snapshot/refs/file metadata.
  Later heads and final states reuse historical bytes with fresh current context.
  Failed final authorization cannot admit source. Expired payloads are reclaimed
  lazily; oversized payloads bypass retention, and process restart refetches the
  same pinned pair. Cold capacity now covers final authorization/admission too.
  Nine application scenarios cover isolation, races, expiry, failure admission
  and entry/byte pressure. HTTP multi-window reconstruction fetches once; a new
  warm-read scenario checks provider independence and revocation/reconfiguration.
  PostgreSQL coverage includes cold-reader restart. No source is persisted or
  exposed outside current scope. Readable/media views, UI, anchors and remaining
  review/merge lifecycle plus operational hardening remain required.
  Full backend workspace tests and Clippy pass, including all 57 application
  scenarios and eleven comparison HTTP scenarios. OpenAPI and editor fixtures
  regenerate without drift. Both CI workflows for the preceding raw-window
  commit completed successfully.


- Bounded readable projection: existing lossless editor blocks and inert GFM
  events now produce contiguous units covering every source byte, including
  metadata, protected definitions/HTML and whitespace. Raw and render identities
  stay distinct; only unique document-local heading markers are trusted. Render
  identity retains formatting, destinations, GFM metadata and nested code info.
  Event/expanded-text/depth budgets precede model construction; the existing
  reference expansion probe now also prevents read-side parser exhaustion from
  masquerading as literal reference text. Sorted range/occurrence lookup avoids
  block-by-heading quadratic scans. Seven engine scenarios cover these source,
  identity, safety and work-limit boundaries. Projection models grant no scope
  or approval and cannot be serialized as whole response DTOs. Pairing, bounded
  readable HTTP/UI, media, review anchors and remaining lifecycle remain work.
  Full backend workspace tests and Clippy pass, including all 66 engine tests.
  OpenAPI and editor fixtures regenerate without drift. Both CI workflows for
  the preceding private-cache commit completed successfully.


- Before/after readable pairing: unique stable headings, exact source and render
  identity precede explicitly labelled section-position inference. Structural
  metadata/trailing units and unpaired duplicates retain complete source coverage.
  Missing files and failed projections stay distinct; unavailable sides require
  raw fallback, while identical complete sources never invent duplicate changes.
  Raw/render/absolute position flags remain separate. Versioned row identities
  bind both full source hashes and unit ranges, with outer file/snapshot/scope
  still required before any review use. Indexed grouping avoids a pair matrix.
  Eight scenarios include every short repeated binary block sequence, verifying
  deterministic one-to-one coverage and visible reorderings alongside identity,
  movement, cardinality and failure cases. Whole pairs are not response DTOs.
  Bounded authenticated readable serving/UI, media, review anchors and remaining
  review/merge lifecycle are still required.
  Full backend workspace tests and Clippy pass, including all 74 engine tests.
  Both CI workflows for the preceding readable-projection commit completed
  successfully.
  OpenAPI and editor fixtures regenerate without drift.


- Bounded readable DTOs: metadata pages expose 1–100 rows with explicit ready,
  absent and raw-required side states; per-row and full-page encoded limits
  prevent unbounded metadata responses. Event windows retain decoded UTF-8/UTF-16
  coordinates, original source ranges, raw/render hashes, code info and initial/
  final inert container stacks. Text/event/JSON budgets preserve huge code lines
  and control-character text without truncation. A counting serializer rejects
  oversized encoded output without allocating a giant JSON string. Protected
  source and oversized indivisible attributes require explicit raw fallback.
  Seven scenarios reconstruct event streams and stack context, complete row pages,
  Unicode/entities, code-language continuation and adversarial bounds/errors.
  Ordered-list restart context preserves current/next and nested item numbers.
  DTO builders perform no I/O or authorization. Application/HTTP integration,
  client/UI, media, review anchors and remaining lifecycle remain required.
  Full backend workspace tests pass, including all 81 engine tests. Clippy and
  formatting pass; OpenAPI and editor fixtures regenerate without drift. The
  previously network-blocked pairing commit was pushed successfully and both
  CI workflows completed successfully.


- Authenticated readable HTTP contract: actor-bound snapshot/file routes expose
  paged unit metadata and decoded event windows, with explicit READY/ABSENT/
  RAW_REQUIRED outcomes. Exact source hashes are checked against the verified
  file pair; scope is rechecked after bounded CPU before any response body.
  Two-slot processing, a 30-second deadline and permit ownership through
  cancellation bound work. Parser/attribute/protected-source fallback cannot
  masquerade as no change. Current private access and provider binding remain
  authoritative for warmed data and historical closure. OpenAPI and the typed
  Angular client capture exact side/cursor/snapshot intent without auto retries.
  Seven HTTP scenarios cover reconstruction, paging, absence/fallback, query/
  scope changes, post-CPU revocation, saturation/backoff and corrupted evidence;
  pending/media tests also cover both routes. Two client scenarios cover captured
  paging and manual replay. AST work is recomputed from bounded cached text;
  AST caching/performance, browser UI, media, review anchors and remaining
  review/merge lifecycle still require implementation/acceptance.
  Workspace regressions pass; the final error-typing refinement passes all 18
  comparison HTTP tests and workspace Clippy. Formatting, frontend production
  build and all 118 frontend tests pass. OpenAPI regenerates consistently and
  the editor fixture has no drift. The restarted API reports ready and both new
  routes require authentication. Both CI workflows for the preceding bounded
  readable-window commit completed successfully.


- Angular comparison lifecycle controller: component-owned intent freezes actor,
  proposal, request UUID and selection. Accepted snapshots are observed/paged
  without new preparation. Response evidence, immutable summary/known file
  descriptors and terminal outcomes are validated before installation. Explicit
  navigation cancels stale generations; polling/timeouts stop at bounded limits
  without false failure. Same-actor authentication can resume accepted observation,
  unaccepted intent requires manual replay, and identity change/logout purges
  private metadata and selection. Context conflicts never silently retarget.
  No-change is distinct from approval. Sixteen lifecycle scenarios cover capture,
  malformed/mixed receipts, paging/navigation, expiry/retry, scope changes and
  reactive getters. Production build and all 134 frontend tests pass. Both CI
  workflows for the preceding readable HTTP commit completed successfully.
  Route/page, body viewers, browser acceptance, media and the remaining review/
  merge lifecycle remain required; the full goal remains unfinished.

- Raw diff OpenAPI contract correction: use the distinct `RawDiffKind` schema
  for equal/delete/insert operations instead of colliding with the inventory's
  document/asset/catalog/other `Kind`. Wire JSON is unchanged. Regenerated the
  checked-in OpenAPI and Angular client. Both API contract tests pass, including
  a regression assertion for the two distinct enum references.

- Routed comparison and raw source viewer: `/changes/:id/diff` restores the
  captured preparation intent or immutable snapshot/page from its URL; proposal
  detail links to it. Latest preparation removes stale snapshot/page selection.
  Hebrew RTL desktop columns place before on the right; narrow layouts carry
  real DOM side labels. Branch and pinned source/target refs, findings, historical
  context, no-change state and file evidence remain visible. Source is escaped
  text with explicit addition/removal markers and optional equal context.
  One 32 KiB raw window lives in page memory; history keeps coordinates only.
  Actor/snapshot/content/file evidence, hashes, UTF-8 ranges, chunk progression,
  response budgets and cross-window continuity are checked before display.
  Scope loss cancels requests and destroys source; retries keep the same cursor.
  Eight raw-window and seven routed-page tests cover navigation, retry, Unicode,
  malformed evidence, empty versus absent files, session changes and inert HTML.
  Production build and all 149 frontend tests pass. Browser discovery returned
  no connected browsers, so visual/keyboard acceptance remains unverified.
  Readable UI, inline word changes, media, selection anchors and the full review/
  merge workflow remain required; this stage does not complete the full goal.

- Readable comparison UI: the default file view pages paired unit metadata and
  loads only the selected before/after units through independent bounded event
  controllers. The existing inert GFM renderer preserves headings, formatting,
  links, tables, lists, code and pinned image context. Continuation reopens known
  container events with ordered-list item numbers, closes the page's remaining
  stack, retains code language metadata and never injects Markdown as HTML.
  Whole-side and per-unit raw fallbacks remain explicit, including an oversized
  atomic event encountered on a later page. Missing sides are distinct from
  empty or unavailable source. Mode/file/actor changes cancel private requests
  and destroy body windows; source is never persisted in browser storage.
  Validators bind metadata/events to captured actor scope, file/snapshot hashes,
  immutable unit summaries, exact cursors, container/list continuity and budgets.
  Added a deterministic Rust-generated readable contract with Hebrew, nested
  ordered lists, long code, tables and protected HTML; CI checks fixture drift.
  Twenty-one new scenarios bring the frontend suite to 170 passing tests; the
  production build, all 81 document-engine tests and engine Clippy pass, and
  readable fixture regeneration matches. Both CI workflows for the preceding
  raw viewer stage completed successfully. Browser visual/keyboard acceptance,
  inline word highlights, dedicated changed-media view, selection anchors and
  the remaining review/merge/export/import work remain open.

- Readable inline word emphasis: complete paired units now get exact visible-word
  comparison with no Unicode/case normalization. Structural block boundaries
  prevent matching across incompatible GFM layouts; formatted leaves retain their
  original block/UTF-16 coordinates. A bounded LCS checks uniqueness of matched
  token identities, suppresses ambiguous repeated-word alignments and caps text,
  tokens, matrix cells and output ranges. Grapheme boundaries preserve niqqud,
  astral/ZWJ emoji and decomposed text. Shared whitespace is not falsely marked
  when punctuation changes. Partial windows keep unit-level change markers.
  The inert renderer overlays semantic ins/del elements with search marks while
  preserving visible text. Readable units use explicit +/- labels and red/green
  context without relying on color alone. Reactive captured-scope ownership also
  gates body/word display when actor, file or selected unit changes.
  Seven algorithm tests include exhaustive optimal alignments for short repeated
  sequences; renderer and view tests cover formatting/search overlap, real Rust
  fixtures, partial-window suppression and identity/selection clearing. Production
  build and all 180 frontend tests pass. Both CI workflows for the preceding
  readable-view stage completed successfully. Changed-media viewing, restorable
  selection anchors, browser acceptance and the full review/merge/bundle lifecycle
  remain open; this is not a completion claim for the full specification.

- Comparison image API: a captured-actor request selects a published private
  file/snapshot and before/after side, never a browser path or Git ref. The shared
  file-reader capacity/deadline covers bounded binary fetch, exact length/Git OID
  and optional SHA checks, content-addressed path/MIME validation, metadata-free
  PNG decoding and display hashing off the executor. The CPU closure owns its
  permit through cancellation. Current authorization is rechecked before/after
  fetch, after decode and immediately before HTTP publication. Missing sides,
  unsupported/executable files, excessive sizes, malformed evidence and provider
  backoff stay explicit; no originals or decoded-image cache are returned.
  A bounded base64url ImageEvidence header binds the PNG body to actor, frozen
  source refs/file/side, original hash/OID/bytes and derivative hash/dimensions.
  OpenAPI and typed blob client are regenerated consistently. Five image reader
  scenarios and four HTTP scenarios cover real fixture pixels, private trailer
  stripping, forged source, absence, revocation and pinned closed/history reads.
  The full backend suite and workspace Clippy pass; local API restarts ready,
  and an anonymous request to the new route returns 401.

- Dedicated image comparison UI: asset entries now render explicit before/right
  and after/left previews with missing-side states instead of a fake text diff.
  Other opaque file kinds report unavailable preview. Each side captures its
  actor/file/snapshot, validates the image evidence header and source descriptor,
  checks PNG MIME/body bounds and hashes the derivative before creating a private
  object URL. The image becomes visible only after browser dimensions match the
  verified response. Retry preserves the exact selection; error/replace/logout/
  navigation/destruction revoke URLs and cancel requests. Late async hashes
  cannot install previews under a new scope. Local invalid/oversized media does
  not trigger a provider read; error JSON returned as Blob is handled explicitly.
  Seven state, three rendered-view, one routed-page and one typed-client scenario
  bring the full frontend suite to 192 passing tests. Production build passes,
  frontend serves locally on 4200, and generated API output has no drift.
  Browser connection remains unavailable, so physical image/layout/keyboard
  acceptance remains open. Restorable selection anchors and all remaining
  review/merge/bundle/production requirements are still part of the active goal.

- Immutable comparison locators: snapshot inventory reads can select the bounded
  page containing a file ID, excluding an ordinal query. PostgreSQL resolves its
  immutable ordinal under current actor-private scope, then the normal page read
  and final status read recheck access/context. This needs no provider IO and
  survives process restart and later proposal closure/head changes. Readable row
  queries similarly locate a paired-unit ID within the verified exact source
  pair on the bounded CPU path, excluding an offset query. Unknown IDs return
  explicit 404; IDs cannot follow a different file or full source pair. Syntax,
  duplicate and mixed-query rejection remain strict. Engine, PostgreSQL and HTTP
  tests cover later pages, private scope, stale identities and no-Git location.
  The full backend suite and workspace Clippy pass. OpenAPI and the typed client
  are regenerated; existing readable fixtures retain their exact contract.

- Restorable comparison selection: Angular URLs now retain snapshot, immutable
  file ID, readable paired-unit ID and readable/raw view. Restoration locates
  exact identities directly instead of scanning or trusting stale page offsets.
  File/unit receipt validation requires the requested identity in the bounded
  returned page; refresh/retry preserves actor and snapshot without preparation.
  Browser back can reuse validated files already in memory; selecting another
  file cancels an obsolete in-flight page. Raw-view URLs select the whole file,
  while unit locators require readable view; applying a unit locator to a media
  file is explicit and cannot fetch an unrelated body. Unknown IDs can return to
  the same snapshot's file/unit list without silently selecting latest refs.
  Latest preparation clears old file/unit locators, mode switches cancel bodies,
  and private selection links contain no actor, source text or approval authority.
  Links target the current actor's private comparison, not a shared formal review.
  Twelve new frontend scenarios bring the suite to 204 passing tests. Production
  build passes, and OpenAPI/readable fixture checks show no drift. Both CI
  workflows for the preceding image-view stage passed. Raw chunk/window position
  links, persisted formal review anchors/decisions, browser/human acceptance and
  all remaining merge/bundle/production requirements remain open.

- Review preparation core (stage 3): a non-deserializable server context and the
  verified complete comparison produce a bounded immutable review plan. The
  candidate validates the full after-book, preserves every changed file, requires
  current saved head/target/version and an editable authorized actor, and rejects
  empty/historical/final/moved-branch or stale-target input. Active qualified
  non-author reviewer assignments must contain distinct product/development
  reviewers, plus design when UI impact is yes. Undecided UI and an outdated base
  remain explicit; no approval outcome is inferred from preparation.
  Canonical fingerprints bind frozen source refs, repository connection, proposal
  metadata, UI impact/reason, policy/configuration versions, assignments and the
  complete change/media manifest. Actor/list ordering/state-only version changes
  do not manufacture a different shared content identity. Metadata fingerprinting
  streams through a bounded buffer rather than encoding whole source bodies.
  Referenced and newly added media become deduplicated verification requirements;
  the pure plan neither fetches binaries nor fabricates decoder receipts. Source
  warnings (including missing alt) and full truncated-diagnostic counts remain
  visible for later review/merge gates. Twelve new cases use the real verified
  comparison loader; all 74 application tests and workspace Clippy pass. Both CI
  workflows for the preceding selection-link stage completed successfully.
  Durable submission/snapshot publication, media verification receipts, PR/check
  orchestration, review anchors/decisions/discussions and review UI still require
  implementation; this pure plan is not an exposed or completed review workflow.

- Durable review configuration: migration 009 stores immutable UI-impact and
  reviewer-assignment revisions plus actor-bound replay receipts. Authenticated
  GET/PUT routes and a generated typed Angular client enforce captured actor,
  CSRF, current organization/edit authority, bounded input, saved head and both
  proposal/configuration versions. Selected reviewers must be active, qualified
  for the domain, and independent of the author. Partial configuration remains
  editable without claiming submission readiness. Reads recompute eligibility;
  membership revocation preserves historical selections. Changed settings advance
  both versions, demote APPROVED to IN_REVIEW, and atomically append audit plus a
  review-invalidation outbox event. Canonical no-ops preserve state and versions.
  Exact retries retain their original receipt after later edits, closure or an
  unresolved Git mutation while still requiring current edit authority.
  A concurrent-write regression identified and fixed a PostgreSQL statement-
  snapshot race: revision lookup now follows the proposal lock. Database guards
  reject history rewrites, late appends, unselected/incomplete revisions and
  manifests bypassed by forcing deferred checks early. Nine new PostgreSQL/HTTP
  scenarios and two application cases pass; the full backend suite and workspace
  Clippy pass. OpenAPI/client regeneration, production frontend build and all 206
  frontend tests pass, including two new typed-client cases. Both CI workflows
  for the previous review-plan commit passed. See `review-configuration.md` for
  the exact contract. Picker/review UI, formal submission/snapshots, decisions,
  discussions and PR/check/merge orchestration remain open.

- Reviewer selection source: an actor-bound read-only endpoint lists current
  eligible reviewers by domain, excluding authors, inactive/unqualified users
  and other organizations. UUID keyset pagination returns at most 50 bounded
  names with explicit continuation, and reauthorizes every page. It makes no Git
  calls and does not change configuration or confer edit authority. Two new
  PostgreSQL/HTTP cases cover filters, strict queries, scope/revocation and all
  55 users across multiple pages; all 11 configuration API scenarios pass.
  Workspace Clippy, generated OpenAPI/client, production build and all 207
  frontend tests pass. A typed-client continuation case preserves actor/domain
  identity. This supplies the future picker; the review UI and formal workflow
  remain open.

- Review configuration UI: `/changes/:id/review` now displays proposal/branch/
  target/state/version context and edits UI impact/reason plus paged named
  reviewer assignments and required flags. It retains selected/revoked reviewers,
  preserves names across pages, explains independence/design requirements and
  permits partial metadata without claiming formal submission or approval.
  Configuration responses include the header context without Git IO. Private
  page state validates response identities, versions, assignments, statuses and
  continuation cursors. An uncertain write retains its exact key/actor/body for
  manual retry, freezes edits and never automatically resubmits. Definite
  validation failures allow correction; stale versions require explicit reload.
  Reason canonicalization matches Rust Unicode White_Space, including U+0085
  and excluding U+FEFF. Router/logout/reload/unload guards protect local work;
  refresh hides it, and actor changes, logout or denied access purge it.
  Ten state, five rendered/router and eighteen evidence cases bring the frontend
  suite to 240 passing tests; production build, the API suite and workspace
  Clippy pass. OpenAPI/client are regenerated. Both CI workflows for the prior
  reviewer-list commit passed. Browser discovery again returned no connections;
  physical keyboard/layout/RTL/narrow-screen acceptance remains open, as do
  formal snapshots, submission/media workers, decisions/discussions, PR/checks,
  merge/base/rollback, bundles and the remaining operational/pilot requirements.

- Authoritative review submission context: a non-deserializable expectation and
  server scope pair current review metadata with the verified comparison's
  repository identity. PostgreSQL enforces active scoped actor/edit authority,
  editable state, saved head and all three versions, a valid active owner and no
  unresolved Git mutation. Immutable revision lookup follows the proposal lock;
  reviewer memberships are fresh, revoked members stay absent/inactive, and
  qualification ordering/duplicates have stable semantic equality. Seven new
  database scenarios cover authority, tenant scope, version gates, revocation,
  owner eligibility, repository configuration and observed concurrent lock waits.
  All 76 application and seven domain tests plus workspace Clippy pass. Both CI
  workflows for the prior configuration-page commit passed. This scope reader
  makes no provider call and publishes no snapshot. See `reviews.md`; verified
  preparation/media orchestration and durable submission/publication remain open.

- Verified review preparation orchestration: `ReviewPreparer` pairs the current
  server scope with a full saved-head/target comparison, checks edit/reviewer
  authority after loading and CPU planning, and observes exact branch/main refs
  through the frozen provider binding before returning a private candidate.
  Authorization changes take precedence over private validation diagnostics.
  A later recheck observes authority/refs without reloading source. Two preparation
  slots and a deadline bound work; CPU closures retain capacity through caller
  cancellation. There is no automatic retry or provider write. Eight new cases
  use the real comparison loader and include malformed scope, revocation at each
  boundary, changed refs, diagnostic suppression, later rechecks, cancellation
  and a virtual-clock deadline/recovery check. All 84 application tests, the full
  backend suite and workspace Clippy pass. Both CI workflows for the preceding
  scope-resolver commit passed. No API/client change is exposed by this stage.
  Media receipts, submission leases, durable shared snapshots and their API/UI,
  PR/checks, decisions/discussions and the remaining full specification are open.

- Review media evidence: candidates can now be consumed into a sealed
  `VerifiedReview` after every required image has passed saved-head byte-count/
  Git-object/content-address checks and bounded MIME/pixel decoding. Referenced
  images are deduplicated and newly added unreferenced images are included.
  Original/derivative bytes are discarded; immutable receipts retain only hashes,
  dimensions and source metadata. The logical identity binds the plan and media
  validation version; a separate digest binds canonical evidence and display
  hashes. Current scope is checked before/after IO and CPU, and final exact refs
  are observed before any complete evidence is returned. Errors identify the
  failing asset and preserve provider backoff without automatic retry. Missing-alt
  and other content findings remain visible for later gates. Twelve new real-
  loader scenarios cover valid/empty scans, reuse, unreferenced media, forged or
  oversized bytes, content hashes, MIME/decoder failure, revoked authority, moved
  refs, policy/actor identity, timeout cleanup and missing-alt preservation. All
  96 application tests and workspace Clippy pass. Both CI workflows for the prior
  preparation commit passed. Durable submission leases, checkpointing, shared
  snapshots, their HTTP/UI flow and all remaining review/merge/bundle/production
  requirements remain open. This step exposes no new API route or approval.

- Durable review submission journal: migration 010 freezes small normalized
  expectations and the server authority digest, with scoped actor-bound request
  replay, private status and atomic operation/job/request/audit reservation.
  New work uses the existing per-proposal mutation gate; identical retries can
  observe their original ticket after later changes while requiring current edit
  authority. Worker leases are bound to attempt as well as owner and expiry,
  including same-worker reclaim. A leased resolver validates that fence before
  excluding exactly its own pending operation, then rechecks current metadata
  and the lease clock. Authority/heartbeat fail if roles change or a blocked read
  outlives its lease. Scoped preparers retain the shared IO/CPU limit. Read-only
  backoff/exhaustion and definite failure are journaled; provider-started/unknown
  work is never retried or unlocked by these paths. Database guards freeze all
  identity rows and prevent orphan jobs; generic helpers cannot claim/complete
  submissions. Eleven new PostgreSQL scenarios bring the context/journal suite
  to 18 passing cases; two new fingerprint cases bring application tests to 98.
  The full backend suite and workspace Clippy pass. Both CI workflows for the
  preceding media-evidence commit passed. No submission endpoint, published
  snapshot or approval is claimed yet. Snapshot publication, worker/API/UI and
  PR/check integration plus all remaining full-spec requirements remain open.

- Atomic shared review snapshots: migration 011 and `PgReviewSnapshots` publish
  sealed evidence only after a lease-bound authority/ref recheck and a second
  transactional authority check. One commit includes the complete immutable
  file/media manifests, frozen review metadata, submission receipt, active
  proposal pointer/version/state, job/operation success, audit and PR-sync outbox
  event. A one-time seal and deferred guards reject incomplete/orphan evidence;
  a final attempt/owner/clock fence rolls back late publication. Only the active
  identical fingerprint can be reused, preserving approved state/version. Head,
  target, base, review metadata and provider-binding changes invalidate that
  pointer; restoring old inputs never reactivates historical approval. Policy
  versions cannot regress. Lost replies and concurrent callers replay the same
  result with current edit authority and no repeated Git work. Organization
  Readers can page through shared metadata/files with current membership checks,
  independently of provider availability; job status remains actor-private.
  Nine new PostgreSQL tests cover real verified text/image pipelines, exact
  manifests and receipts, pagination, active reuse/history, private/shared
  access and revocation, stale scope/refs/attempts, concurrent replay, injected
  outbox failure, expiry after writes, incomplete sealing, null media receipts,
  missing publication outcomes, immutable rows and truncation. The review suite
  now passes 27 tests; the full backend suite and workspace Clippy pass. Both
  workflows for the preceding submission-journal commit passed. Public HTTP and
  worker wiring, shared diff/image bodies, PR/check processing, decisions,
  discussions, approvals, merge, bundles and production acceptance remain open.

- Durable review snapshot worker: `ReviewWorker` now drives pending submission
  jobs through lease-bound comparison preparation, complete media verification
  and atomic shared publication. Preparation uses authority-checked 60-second
  leases renewed every 15 seconds; heartbeat waits and publication share the
  processing deadline. Publication has no competing heartbeat and retains its
  own final fence. Safe transient reads use journaled bounded backoff and provider
  retry-after; invalid content/media, denied/stale authority and moved refs fail
  without persisting private diagnostics. Database publication uncertainty leaves
  work for receipt observation or expiry/reclaim. Replaced attempts cannot fail
  newer owners. Shutdown cancels pending reads; expired read-only work restarts,
  without repeating Git writes. The API starts one review worker with a default
  900-second timeout (30–900 allowed), sharing the configured frozen provider
  factory and preparation capacity. Eleven new PostgreSQL worker scenarios cover
  actual text/image completion, idle behavior, backoff, retry exhaustion, authority
  revocation before/during reads, stale attempts, shutdown/reclaim, processing
  deadline and publication rollback/recovery. A separate application-state test
  verifies configured-source wiring and a missing-provider failure. The context/
  journal/snapshot/worker suite passes 38 tests; the full backend suite passes
  412 tests with two existing performance measurements excluded. Workspace Clippy
  passes. Both workflows for the preceding snapshot-publication commit passed.
  Public submission/status/snapshot endpoints and their frontend flow, PR/check
  processing, checkpointed scans and all remaining full-spec work remain open.

- Authenticated review submission/shared snapshot HTTP: `POST /proposals/:id/submit`
  queues or exactly replays a small actor-bound intent with CSRF/origin, current
  edit authority, strict input and expected-version checks. Generic job status
  now returns typed, backed snapshot publication to the original actor only and
  rejects ambiguous query parameters. Organization members, including Readers,
  can inspect shared typed snapshot metadata, stable cursor history, complete
  paginated file descriptors and media receipts without Git IO. History remains
  available after closure/provider changes; current-metadata flags do not imply
  fresh refs or approval. Owned read schemas do not construct sealed evidence;
  private source bodies, provider IDs and authority/job payloads stay excluded.
  Migration 012 indexes organization-serialized admission: actor/organization
  unresolved limits are 2/12 and ten-minute new-request limits 10/60. Terminal
  requests still count, exact replay bypasses limits, and rejected admission
  creates no partial work. Eleven new HTTP integration scenarios cover the real
  queued-to-published text/image flow, private/shared scope and revocation,
  strict/malformed/oversized requests, all CAS versions, busy/idempotency/closure,
  immutable history during new publication, unbacked success, concurrent actor
  admission and both organization quotas. All 423 backend tests and workspace
  Clippy pass; frontend build and all 240 tests pass with the updated OpenAPI and
  generated client. Two existing performance measurements remain excluded. Both
  workflows for the preceding worker commit passed. Frontend submission/shared
  review, shared raw/readable/image bodies, PR/checks, decisions/discussions,
  approvals and the remaining full specification are still open.

- Review submission/shared snapshot frontend: a page at
  `/changes/:id/review/snapshots` now links saved-version preflight, explicit
  submission, actor-private job observation and shared snapshot history/manifests.
  The body/key/actor remain frozen through uncertain responses; only explicit
  retry can POST again. Polls and restored job URLs observe existing work without
  reconstructing writes. The page validates scope, receipt identities, applied
  versions, UTC history ordering and all complete file/media metadata before
  display. Session refresh hides private data and resumes reads only for the same
  actor; account changes/logout purge it, and denied private access clears shared
  display before reload. Synchronous event guards cover queued actions during an
  identity switch. Route/logout/unload guards retain pending intent, and URL state
  preserves snapshot, file/media pages, history cursor and private job observation.
  History now includes current branch/title/number/target without provider IO;
  proposal-detail preflight honors an optional captured-actor header. The OpenAPI
  and generated client are updated. Thirty-nine new frontend cases bring the suite
  to 279 passing tests across 37 files; production build passes. One new backend
  actor-header scenario brings the workspace to 424 passing tests, with two existing
  performance measurements excluded. Workspace Clippy passes. Both workflows for
  the preceding review-API commit passed. No browser was available for visual
  verification; physical keyboard, visual RTL and 320px acceptance remain open.
  Shared raw/readable/image bodies, PR/check integration, decisions/discussions,
  approvals, merge, bundles and the remaining full specification are still open.

- Shared snapshot body authorization: immutable review file manifests now feed
  the verified text/image reader through current organization membership and
  frozen repository/installation/branch checks. Historical heads remain readable
  after head/target, policy and closure changes. Shared after-image derivatives
  must match their sealed validation version, source/display hashes and dimensions.
  Private and shared readers have separate caches and share bounded read capacity.
  Six PostgreSQL scenarios cover Reader access, historical source, private/foreign
  locators, cache isolation, provider binding changes and mid-read revocation;
  two application cases cover shared capacity and tampered image receipts.
  The full reader-stage backend suite passed 432 tests with two existing
  performance measurements excluded; workspace Clippy passed.
  Shared body HTTP/frontend wiring and the remaining full-spec work remain open.

- Shared snapshot content HTTP: four authenticated routes expose raw source
  windows, readable file metadata, readable unit events and verified PNG bodies
  under the immutable shared snapshot path. Renderers receive the shared reader
  explicitly; private comparison authorization remains separate. Queries cannot
  replace snapshot identity or choose refs/paths, captured actors are required,
  current authority is checked after processing, and responses retain no-store,
  bounded capacity, safe fallback and provider backoff behavior. OpenAPI and the
  generated TypeScript contract include the shared operations. Five PostgreSQL
  HTTP scenarios cover all body types, sealed media receipts, historical reads,
  Reader/foreign/private scope, strict queries, binding/cache revocation, final
  post-processing revocation, forged source, backoff and capacity.
  Validation passes all 106 API tests (one existing performance measurement
  excluded), workspace Clippy, the frontend build and all 279 frontend tests.
  Shared body UI, PR/checks, decisions/discussions, approvals and all remaining
  specification work remain open.


- Shared snapshot content frontend: validated manifest files now open shared raw,
  readable-unit and image comparisons. A page-local transport reuses the existing
  bounded controllers while private comparison pages retain their original API.
  Snapshot/file/mode/unit coordinates survive URLs and browser navigation; file or
  snapshot page changes clear dependent selection. Actor and complete immutable
  source evidence gate display, including immediate hiding of prior-file raw
  output. Mid-read denials clear the entire snapshot until explicit reload;
  identity/route/destruction cancel requests and revoke image URLs. Raw markup
  stays inert and before/after changes have text labels. Twenty-six new tests
  cover transport scope, strict URLs, shared renderer/event/image wiring, malformed
  evidence, cancellation, account changes, denial/reload and stale-file display.
  All 305 frontend tests across 40 files and the production build pass. Both CI
  workflows for the preceding HTTP commit passed. No browser is available for
  physical keyboard, visual RTL or 320px verification. Shared inline referenced
  images remain alt-text placeholders; PR/checks, decisions/discussions, approvals,
  merge, bundles and all remaining specification work remain open.

- Shared sealed referenced-media HTTP: content-addressed after-images now have a
  snapshot media route independent of the changed-file inventory. Current active
  membership and the frozen repository/installation/branch gate the existing
  bounded image reader; source OID/length/hash, policy version, display hash and
  dimensions must match the immutable receipt. The route accepts no query/ref
  overrides and emits only metadata-free PNG plus `X-Review-Media` identity
  evidence. Domain-separated media IDs do not fabricate file additions. Four
  database scenarios include unchanged reused assets, historical reads, actual
  private snapshot rejection, foreign/path/identity substitution, binding changes
  and membership revocation. Three HTTP scenarios cover real unchanged referenced
  media, historical closure, sealed proof/body identity, strict scope/queries,
  provider backoff, forged/missing bytes and mid-read revocation. All 48 review
  authorization database tests and 109 API tests pass; the full workspace passes
  444 tests with two existing performance measurements excluded. Workspace Clippy
  and the frontend build pass with updated OpenAPI/generated types. Both workflows for
  the preceding shared comparison UI commit passed. Inline rendering and referenced
  before-image authority remain open, along with PR/checks, discussions/decisions,
  approvals, merge, bundles and all remaining full-spec work.


- Shared inline after-images: readable after-side events now receive explicit
  frozen media authority and use the sealed referenced-media endpoint, including
  assets absent from the changed-file inventory. Images load once near the viewport
  or from an accessible load button; unsupported viewport observation retains the
  button, and failures retry only on user action. Client proof validates actor,
  snapshot/content/head/base, path, validation version, source/display bounds,
  media identity hash and PNG body hash before creating a URL. Live identity is
  checked after each hash; decoded dimensions gate visible pixels. Scope/identity
  loss cancels requests and revokes URLs; media denial purges sibling source.
  Thirty-five new tests cover malformed/foreign evidence, lazy/manual loading,
  hashing/account races, revocation, explicit backoff, inert destinations/alt text,
  actor-bound media transport and after-only renderer context. All 340 frontend
  tests across 43 files and the production build pass. Both workflows for the
  preceding media API commit passed. Referenced before-image authority, physical
  keyboard/RTL/320px verification, PR/checks, discussions/decisions, approvals,
  merge, bundles and the remaining full specification remain open.

- Referenced before-image authority and HTTP: the exact shared before-document is
  verified before its bounded canonical image events can authorize a media path.
  The frozen base tree must contain one regular, size-bounded asset; Git OID,
  length, content-addressed hash, real image type and metadata-free PNG derivative
  are verified. Tree/reference/image work shares the existing two reader slots
  and CPU permits survive cancellation. Current access is rechecked after every
  async step and before response publication. A dedicated before-media route and
  evidence header bind original document path/OID/hash, snapshot, base, asset and
  display; no after receipt or artificial file change is claimed. Missing local
  source/reference and bounded-parser/tree failures are distinct 422 fallbacks;
  scoped access denials retain their normal behavior. Two application tests cover
  tree entry/type/size/count limits, four PostgreSQL scenarios cover canonical
  versus inert references, historical source, foreign/private/provider scope,
  forged bytes and each revocation boundary, and three HTTP scenarios cover proof,
  strict scope/queries, local fallback and post-CPU/mid-binary revocation. OpenAPI
  and generated types are updated. All 453 backend tests pass with two existing
  performance measurements excluded; workspace Clippy and the frontend build pass.
  Both workflows for the preceding inline after-image commit passed.
  Before-image UI integration, visual acceptance,
  PR/checks, decisions/discussions, approvals, merge, bundles and the remaining full
  specification remain open.


- Shared inline before-images: validated readable before-units now receive their
  original document path/OID/hash and changed-file identity and load through the
  document-bound before-media endpoint. Before/after proof headers and scopes are
  distinct; malformed or mismatched document proof cannot fall back to after
  authority. The current before-image engine version is checked independently of
  the stored after-receipt version. The existing lazy loader verifies bounded
  image proof, PNG hash and decoded dimensions, cancels work on document/account
  changes and revokes prior URLs. Missing before references remain local 422
  fallbacks while scoped denial still purges sibling content. Eighteen new cases
  cover swapped/malformed proofs, exact request scope, async identity/hash races,
  source changes, lazy renderer integration and local fallback retention. All 358
  frontend tests across 44 files and the production build pass. Both workflows for
  the preceding before-media API commit passed. No browser is connected, so
  physical keyboard, visual RTL and 320px acceptance remain open. PR/checks,
  decisions/discussions, approvals, merge, bundles and all remaining specification
  work remain open.

- GitHub PR provider capability: a separate typed interface now supports scoped
  observations, bounded all-state discovery, explicit draft creation and title/body
  updates. PR operations require the numeric repository binding established by
  verified GitHub App metadata, and validate both repositories, proposal branch,
  main target, commit identities and canonical URL. Discovery omits the base
  filter so retargeting cannot hide a candidate and falsely justify a new PR;
  duplicates, overfull pages, scan limits and pending read statuses fail closed.
  Updates validate an open PR before writing and preserve its provider identity
  and draft state. Cut-off replies, redirects, server failures, unexpected status
  and mismatched write receipts remain uncertain; writes never automatically retry.
  Eleven new tests cover contracts, scope, pagination, forks/retargeting, unsafe
  metadata/URLs, metadata-only writes, lost replies, rate limits and uncertainty.
  All 464 backend tests pass with two existing performance measurements excluded;
  workspace Clippy passes and the exported OpenAPI remains unchanged. Both CI
  workflows for the preceding before-image UI commit passed.
  The provider design and remaining integration are recorded in
  `docs/pull-requests.md`. Application journal/outbox consumption, stable proposal
  PR binding, required checks and frontend status are still pending, together with
  decisions/discussions, approvals, merge, bundles and the remaining full scope.


- Immutable PR sync intent and reconciliation contract: a server-owned capture
  binds actor, scope, frozen repository/refs, snapshot/evidence/authority digests,
  versions and exact PR metadata with a canonical request hash. Restore reuses the
  stored body instead of rerendering an uncertain attempt. The bounded projection
  includes a snapshot-pinned site link, description, UI impact, questions and
  development links; quoted text cannot inject ownership markers or mentions and
  incomplete question coverage stays explicit. Pure decisions allow new drafts
  only before a write starts and with no existing binding/candidate; unknown or
  bound absence remains observation. Exact receipts reconcile; foreign, closed,
  merged, ready, duplicate, malformed/unowned and stale candidates cannot authorize
  writes. Ten new cases verify capture/restore, immutable scope and metadata,
  unsafe origins/links, marker injection, bounds, unknown writes and reconciliation.
  All 474 backend tests pass with two existing performance measurements excluded;
  workspace Clippy passes. Both workflows for the preceding PR provider commit
  passed. Database outbox admission, leases, durable PR identity/results, runtime
  synchronization/check workers and frontend status remain pending, together with
  all remaining review, merge, bundle, security/operations and pilot requirements.

- Bound PR provider factory: PR synchronization now has an explicit provider
  capability separate from content access. The GitHub source checks the captured
  repository UUID, numeric repository, installation and main target before
  connecting, and shares its verified adapter/token cache across both interfaces.
  Cache entries remain scoped to the complete binding and expire with the existing
  safety margin. Malformed bindings fail before database/provider IO; changed
  configuration fails before credential selection. Three focused checks cover
  isolation, expiry, invalid bindings and actual PostgreSQL configuration changes.
  All 477 backend tests pass with two existing performance measurements excluded;
  workspace Clippy and formatting checks pass.
  The synchronization journal, outbox delivery, worker, durable PR identity/results,
  required checks and frontend status remain pending alongside the full remaining
  specification.

- Durable PR synchronization admission (migration 013): a current original editor
  can atomically deliver a backed review-publication event into an immutable PR
  intent, dedicated operation/job and audit receipt. Captures require the exact
  active sealed snapshot, repository binding, refs and current policy/configuration;
  strict event validation checks the successful source submission/result/job.
  Exact concurrent/repeated delivery restores stored metadata without rerendering,
  even after later metadata/site changes, while current access remains mandatory.
  Per-proposal PR serialization is independent from content mutations; actor and
  organization quotas apply only to new admissions. Database guards preserve
  intents/events/scopes, reject incomplete admission and prevent generic provider
  mutation/success. Eleven PostgreSQL cases cover concurrency, rollback, forged
  flags/evidence, stale/foreign scope, revocation, quota replay, invalid projections,
  immutable history and continued content-review submission. All 488 backend tests
  pass with two existing performance measurements excluded; workspace Clippy and
  formatting pass, and OpenAPI is unchanged. Both workflows for the preceding
  factory commit passed. Dispatch, stale-event
  handling, fenced PR mutation/reconciliation leases, durable PR identity/results,
  required checks and frontend synchronization status remain pending, together
  with decisions/discussions, approvals, merge, bundles and all remaining scope.

- Fenced PR journal (migration 014): worker/attempt/deadline leases now restore the
  exact stored intent. Fresh authority gates new writes; an immutable CREATE/UPDATE
  record and audit precede provider IO. Unknown/reclaimed writes stay read-only,
  and same-worker reuse cannot bypass attempt fencing. Bounded exhaustion releases
  only untouched work; started uncertainty retains its proposal slot. Exact owned
  observations atomically persist one scoped provider PR identity, immutable result,
  audit and job/operation outcome. Superseded contexts resolve without claiming the
  old snapshot is synchronized and preserve the PR identity for later updates.
  Current editor access and frozen binding still gate read-only recovery after
  proposal closure. Fourteen new PostgreSQL cases verify complete/rollback paths,
  lost leases, metadata/access/binding changes, exhausted/crashed workers, generic
  success rejection, identity immutability and updating the same PR. All 502 backend
  tests pass with two existing performance measurements excluded; Clippy and
  formatting pass, and OpenAPI is unchanged. Both workflows for the preceding
  admission commit passed. Runtime
  provider orchestration/outbox dispatch, explicit rejection/operator recovery,
  synchronization status/checks, decisions/discussions, approvals, merge, bundles
  and every remaining full-spec requirement remain open.

- Runtime PR synchronization worker: the API runs one worker with a bounded
  30–900 second attempt deadline (default 120). Separate provider capabilities use
  the same verified GitHub source. Two-candidate discovery, direct PR reads, live
  branch/main checks and fresh local authority gate one draft-create/metadata
  update. Positive replies are read back before fenced publication. Unknown and
  reclaimed writes only observe, including under eventual absence and shutdown.
  Long-call and between-call renewals preserve the 60-second lease without racing
  the worker's own journal transactions. Eighteen PostgreSQL cases cover create,
  update, lost replies, missing/foreign/conflicting candidates, list/GET races,
  backoff, ref drift, revocation, superseded metadata, cancellation and renewals.
  All 520 backend tests pass with two existing performance measurements excluded;
  Clippy and formatting pass, and OpenAPI is unchanged. Local API startup confirms
  one PR worker and readiness; both workflows for the preceding journal commit
  passed. Automatic outbox dispatch, explicit rejection/operator recovery, status
  API/UI and required checks remain pending, together with every remaining review,
  merge, bundle, security/operations and acceptance requirement in the full scope.

- Automatic PR publication dispatch (migration 015): a runtime dispatcher derives
  the original actor from canonical, backed publication evidence and atomically
  admits current snapshots into the existing PR journal. Explicit admission and
  background delivery share one implementation, transport record and audit.
  Busy/quota/access/setup cases schedule durable retries; stale snapshots are
  skipped and malformed/unbacked/invalid projections are quarantined without
  changing saved proposal content or state. Captured envelopes and terminal
  outcomes are immutable, and delivery never claims provider synchronization or
  approval. Existing intents are backfilled without changing jobs or unknown
  writes. Sixteen dispatcher cases plus a synthetic saved-review-to-draft-provider
  case cover races, retries, rollback, malformed scope, current access, upgrades
  and preservation of saved snapshots. All 537 backend tests pass with two existing
  performance measurements excluded; Clippy and formatting pass, and OpenAPI is
  unchanged. Migration 015 is applied locally, and API startup confirms one
  dispatcher, one PR worker and readiness with a configured public origin.
  Explicit recovery after correction/rejection/exhaustion/revocation, status API/UI,
  required checks, decisions/discussions, approvals, merge, bundles and the full
  remaining security/operations and acceptance scope remain open.

- Shared PR status API (migration 016): current organization readers can inspect
  stored synchronization evidence for one exact READY snapshot without provider
  calls, job mutations or private worker identifiers and payloads. One coherent
  repeatable-read transaction separates latest publication transport, planned
  work, proposal-wide unresolved writes and the last stored provider observation.
  Resubmitting an identical snapshot selects the latest submission; observations
  belonging to another snapshot stay explicit. Closed/superseded contexts cannot
  claim current synchronization, and changed provider bindings hide PR links.
  Safe reason enums and decimal PR numbers preserve privacy and browser identity.
  Seven PostgreSQL cases and two HTTP cases verify these distinctions, current
  access, actor headers, strict queries and absence of provider IO or new jobs.
  All 546 backend tests pass with two existing performance measurements excluded;
  Clippy and formatting pass. OpenAPI and the generated client are updated.
  Migration 016 is applied locally; the restarted API is ready with one PR worker
  and one dispatcher. Both workflows for the preceding dispatcher commit passed.
  Explicit recovery, required checks, decisions/discussions, approvals, merge,
  bundles and all other unfinished full-spec requirements remain open.

- PR status in shared review: the selected snapshot now shows queued/observed/
  retry/failure/reconciliation phases, planned retries and a validated GitHub link.
  Stored observation time and site read time are distinct; historical observations
  and uncertain writes remain explicit, with no implied approval or merge readiness.
  Refresh and bounded pending-work polling use GET only. Status outages preserve
  the saved review; scoped denial purges the parent snapshot/body. Generation,
  live actor and logout checks discard late responses and hide links immediately.
  Client validation binds snapshot/ref/fingerprint evidence, bounds decimal provider
  identity and rejects unsafe/mismatched URLs before rendering a link. All 396
  frontend tests pass across 46 files, including evidence, async scope, polling,
  local failure and parent denial cases; the production build passes without
  warnings. Browser verification could not run because no browser is connected;
  physical keyboard, RTL and 320px acceptance remain open. Explicit PR recovery,
  required checks and every remaining full-spec requirement remain pending.

- Explicit PR recovery (migration 017): active organization admins can admit a
  bounded eight-attempt window for the same stopped operation. Attempt numbers,
  original metadata and write markers remain immutable; untouched work requires
  fresh original editor authority and context, while started writes only observe.
  Current admin delegation permits observation after editor revocation or proposal
  closure, with SUPERSEDED receipts when original authority is gone. Revoked/latest
  grants, replay scope, quotas and database guards prevent blind resets or another
  provider write. Latest-publication status stays separate from stopped work when
  an identical snapshot is resubmitted. Twelve database/worker cases and four HTTP
  cases cover recovery, rollback, migration upgrade, access, races and lost replies.
  All 562 backend tests pass with two existing performance measurements excluded;
  Clippy and formatting pass. OpenAPI and generated client are updated. Migration
  017 is applied locally. Admin controls retain the same request ID after an
  uncertain response and only POST on explicit action; 404 frontend tests and the
  production build pass. Commits e84a488 and 0d8fc6c are pushed, and both CI
  workflows passed. Definitive provider rejection/negative-proof resolution,
  external closed/merged PR synchronization, transport correction, required checks
  and all remaining review, merge, bundle and operational requirements stay open.

- Required review-policy calculation: a pure domain evaluator now computes
  pending/failure/success for the exact current snapshot, refs and policy. It
  reuses independent qualified approval rules, requires every extra mandatory
  reviewer and rejects ambiguous current authority/decision evidence. Explicit
  unknown/pending/failed/passed states cover base update, content/media validation,
  mandatory section coverage, blocking discussions and product questions. Eight
  new cases cover all gates, stale refs/policy, revocation, self/foreign approval,
  extra reviewers, duplicate evidence and proposal lifecycle. All 15 domain tests
  pass; workspace Clippy and formatting pass. Provider publication, current-evidence readers, persisted official reviews,
  section coverage and blocker workflows still need integration; this evaluator
  is not advertised as runtime check enforcement or merge authorization. The full
  remaining specification stays active.

- Official review persistence (migration 018): immutable snapshot decisions now
  capture the qualified independent reviewer, domain, fingerprint, refs, policy,
  configuration and explanation. A latest non-comment pointer keeps comments from
  withdrawing approvals or revision requests. New decisions check current role,
  frozen assignment and snapshot before and after bounded live provider reads;
  all-changes approval requires a decided UI impact and an updated recorded/Git
  merge base. Decision, pointer, audit and recalculation event commit atomically.
  Exact replay preserves one receipt/event, including after closure, while fresh
  role checks still apply. Revision requests change the proposal to
  CHANGES_REQUESTED; replacing the last current qualified request restores
  IN_REVIEW, without claiming final approval or publishing content. Seven database
  cases cover normal decisions/comments, concurrent replay, current eligibility,
  provider drift, outdated base, mid-IO revocation, quota and audit rollback.
  The audit test now verifies ordinary and cascading truncate rejection with the
  new durable review references. All 577 backend tests pass with two existing
  performance measurements excluded; workspace Clippy and formatting pass, and
  OpenAPI is unchanged. Migration 018 is applied locally and the API reports ready.
  Official-review
  HTTP/history APIs, provider-request admission/backoff, reviewer UI, section
  coverage, current-evidence/check publication and the full remaining scope are
  still pending.

- Official review endpoints and provider admission (migration 019): shared members
  can read immutable revision-paged decision history without provider calls;
  qualified assigned reviewers can submit scoped decisions with actor/CSRF checks
  and exact receipt replay. History distinguishes the effective decision, current
  reviewer eligibility and validity for stored metadata. Durable provider-read
  admission charges failed attempts and binds their request bodies; an eight-slot
  service bound keeps provider reads from holding database connections. Repository
  cooldowns preserve Retry-After across requests/reviewers, and source failures
  receive content-free audit records. Nine new database/HTTP cases cover history,
  scope, authorization, replay, failed-read quota, capacity and shared backoff.
  All 586 backend tests pass with two existing performance measurements excluded;
  workspace Clippy passes. OpenAPI and the generated client are updated.
  Migration 019 is applied locally. Required-check publication/current-evidence
  assembly, section coverage, discussion/product blockers, merge, bundles and all
  remaining full-spec requirements remain open.

- Official reviewer controls: the selected saved snapshot now displays paged
  decision history, current assignment hints and explicit domain-scoped comment,
  revision-request and approve-all controls. Full approval scope and unseen-content
  warnings stay visible; every action requires an explanation. Captured immutable
  request IDs survive uncertain replies for explicit replay, while history refresh
  remains GET-only and Retry-After prevents premature retry. Live actor/logout/
  snapshot checks reject late responses; scoped denial clears sibling content and
  notes. Route/query changes, reload, logout and unload guard unsent notes or
  unresolved requests. Saved decisions refresh proposal metadata without replacing
  the displayed immutable snapshot. All 427 frontend tests pass across 48 files;
  the production build passes. The restarted local API is ready and the live
  decisions route enforces authentication. Browser verification could not run
  because no browser is connected; physical keyboard/RTL/320px acceptance remains
  open. Required policy/check integration, sections/discussions/product decisions,
  merge, bundles and all unfinished full-spec requirements remain pending.

- Discussion source anchors: exact document, stable-section and before/after
  line-range evidence can now be captured without accepting browser-supplied byte
  positions, hashes or quotes. Original UTF-8/CRLF bytes, full-source/range hashes
  and bounded plain-text context survive; changed source never relocates an
  anchor. Sections retain non-visible content and work independently of the
  changed-file manifest. Ten new tests cover Unicode, bounds, duplicate/missing
  section identities, code-fence markers, images and missing final newlines.
  This is the source-processing layer only; authenticated snapshot binding,
  discussion persistence/API/UI, blocking resolution and all remaining full-spec
  work are still pending. See `docs/discussions.md`.

- Discussion authorization rules: current non-Reader membership and repository
  access are required even for a creator's own threads/messages. Only message
  authors can edit/tombstone; thread resolution, reopening and blocking changes
  have distinct role checks. Independent reviewer blocking provenance is
  monotonic, preventing proposal authors (including Admins) from clearing the
  requirement through resolution or unmarking, role changes or later reopening.
  Unresolved blockers remain blockers regardless of age or tombstones. Comments
  preserve exact text with a 10,000-Unicode-scalar limit. Nine new domain cases
  cover permissions, revocation, author bypasses, independent provenance and text
  boundaries. These pure rules await authenticated database/context integration;
  no discussion endpoints or runtime merge enforcement are claimed. All remaining
  specification requirements stay active.

- Verified changed-file discussion anchors: the immutable file reader now builds
  opaque before/after anchor evidence from size/blob/SHA-256-verified Git source,
  preserving historical snapshot, provider binding, rename path and exact commit.
  Bounded selection processing shares reader capacity/deadlines and rechecks
  access before/after CPU work; absent and empty sides remain distinct. Strict
  selection decoding rejects forged source locators/quotes/hashes, including
  unknown fields on document selections. Six new application cases cover renamed
  historical sides, cache reuse, empty/absent sides, tampering, invalid requests,
  mid-processing revocation/context drift and later actor/scope rechecks. This is
  read evidence, not permission to write a discussion. Full-book unchanged-file
  resolution, transactional discussion persistence, APIs/UI and full-spec runtime
  integration remain pending. All 611 backend tests pass, with two existing
  performance measurements excluded; workspace Clippy and formatting pass. No
  migration or public API contract changed. The first two discussion stages also
  passed both Backend and Frontend CI before this integration stage was pushed.

- Discussion ledger (migration 020): immutable origins bind proposal or READY
  snapshot context; append-only revisions preserve thread state, independent
  reviewer provenance and separate comment versions, including edits and
  tombstones. Database guards enforce current membership, message ownership,
  resolution authority, immutable event envelopes and atomic audit/outbox proof.
  Durable admissions bind actor/scope/request hashes and enforce serialized
  actor/organization quotas. Six database cases cover tombstone/reopen/role
  behavior, rollback and immutability, message versions and revocation, nonce/quota
  enforcement, eleven valid/forged origin variants and concurrent transitions.
  The mutation service, APIs/UI, unchanged-document resolver, provider discussion
  synchronization and all remaining full-spec integration remain pending.

- Authenticated discussion mutation service: opaque admissions check current
  membership and expected context before source work; completion rechecks locks,
  scope and exact verified file selection before atomically opening a thread.
  Proposal-wide discussions require no saved snapshot/provider read. Replies,
  edits/tombstones and resolution/blocking changes use separate expected thread
  and comment versions, domain permissions and atomic audit/event receipts.
  Exact actor/scope/body replay bypasses new quota/source work while still
  checking current access; failed/abandoned source admissions stay charged.
  Historical source never moves to the current head. Eleven service database cases
  and a request-decoding security case cover real reader proofs, replay/races,
  current authority, scope drift, audit rollback/recovery, Unicode limits and
  actor/organization quotas, including a real official revision request retained
  after its separate discussion message is tombstoned. The full backend run passes
  628 tests with two existing performance measurements excluded; the final
  17-case discussion run also passes, including that additional retention case.
  Workspace Clippy and formatting pass. Migration 020 is applied locally; the
  public API contract is unchanged. Read endpoints, HTTP orchestration/source backoff,
  reviewer UI, unchanged-document anchors, provider/check integration and every
  unfinished full-spec requirement remain pending.

- Current discussion reads: member-scoped repeatable-read projections now expose
  original immutable anchors, thread state, current message bodies/tombstones,
  author/resolver identities and UTC times. Current-role capabilities preserve
  author-only message changes and independent-reviewer blocker rules. Scoped
  keyset pages retain creation order; continued comment paging requires the same
  thread version and rejects intervening changes. Old/edited message bodies are
  not returned. Outdated context uses recorded refs/bindings without provider IO;
  metadata-only changes preserve context and all unresolved historical blockers
  still count. Migration 021 adds thread/message/resolution indexes. Five new
  database cases cover roles, tombstones, resolution identity, pagination,
  current access, stale origins and provider-free reads. Read HTTP routes,
  mutation orchestration/source backoff, reviewer UI and full-spec integration
  are tracked as separate stages.

- Discussion read HTTP: authenticated proposal-scoped thread and comment routes
  require the captured actor, reject unknown/invalid queries and foreign cursors,
  preserve no-store headers and return explicit stale-paging errors. Two HTTP
  cases verify Reader access without write capabilities, tombstone privacy,
  revocation, actor binding and scope without provider reads. OpenAPI and the
  generated TypeScript client are updated. The sequential full backend run passes
  all 636 tests, with two existing performance measurements excluded; workspace
  Clippy/formatting and the frontend production build pass. Migration 021 is
  applied locally; the restarted API is ready and both live read routes require
  authentication. Overlapping focused/full local SQLx runs reproduced deterministic
  fixture database collisions; README now documents sequential PostgreSQL test
  invocations. No mutation timeout or concurrency rule was weakened. Mutation
  HTTP/source backoff, reviewer UI, unchanged-document anchors, provider/check
  integration and all unfinished specification scope remain pending.

- Shared review-source cooldown: official-review provider backoff now delegates
  to a reusable repository-connection helper, preserving the existing durable
  table and exact organization/repository/remote/installation key. Remaining
  Retry-After is rounded up and bounded; concurrent updates keep the longest
  delay. All 11 official-review database cases pass with this extraction, and
  workspace Clippy passes. Discussion source orchestration and write HTTP are
  separate integration stages; the full remaining specification stays active.

- Discussion write orchestration and HTTP: authorized sessions can now open
  proposal/snapshot/file discussions and submit versioned replies, edits,
  tombstones, resolution/reopening and blocking changes. Actor/Origin/CSRF checks,
  strict intent decoding, 128-KiB limits, current authority and immutable source
  proofs precede persistence. General comments and other actions do not require
  Git IO; new anchors share durable provider cooldown with official reviews.
  Source failures/cooldown and content-free audit commit atomically; lost access
  never exposes source, and a late failed duplicate read returns any exact
  receipt already committed by an overlapping request. Migration 022 prevents
  newly unresolved blockers entering `MERGING` in both service and database,
  preserving safe commenting and receipt replay. Seven new HTTP cases, a real
  source/replay database case, a database merge-barrier case and nested-delay
  unit coverage pass. The full backend run passes all 646 tests, with two existing
  performance measurements excluded; workspace Clippy and formatting pass.
  OpenAPI and the generated client are updated; the frontend production build
  passes. Migration 022 is applied locally; the restarted API is ready and both
  live write routes require authentication with no-store responses. The full
  specification, including unchanged-document/media anchors, reviewer UI,
  provider/check/merge integration, bundles and remaining requirements, stays
  active.

- Discussion interface: the shared review page now includes member-scoped history,
  plain-text messages and original anchor context, replies, author-only editing
  and tombstones, resolution/reopening and blocking controls. Drafts capture their
  proposal/snapshot/file side and versions; source proofs remain server-owned.
  Explicit context updates preserve draft text. Frozen request IDs/bodies survive
  unknown outcomes and Retry-After, with explicit retries and GET-only refresh.
  Route/file changes, reload, logout and unload protect drafts, and actor/context
  changes or scope loss purge private data. Metadata refresh preserves drafts.
  All 449 frontend tests in 51 files and the production build pass, including
  evidence validation, scoped API calls, replay uncertainty, merge-barrier
  capabilities, Unicode limits, message ownership and parent navigation guards.
  No backend schema or behavior changes in this stage. Browser discovery reports
  no available browser; physical keyboard/RTL/320px review remains pending.
  Unchanged-document/media anchors, provider/check/merge integration, bundles and
  every other unfinished requirement in the full specification remain active.

- Complete review-book preparation: review plans now retain all head documents
  in catalog order, including unchanged documents, with immutable source
  descriptors and identities bound to repository/head/source metadata. Source
  bodies stay outside the manifest. Plan fingerprint version 2 includes this
  complete manifest while preserving actor/order/state-only stability. An
  unchanged-document case verifies that the diff still contains only actual
  changes. All 120 application tests pass. Durable publication and discussion
  reads from this evidence are subsequent stages; the full goal remains active.

- Durable complete-book evidence: migration 023 and the fenced publisher now
  atomically seal the complete head-book manifest, including unchanged documents.
  Database guards enforce descriptor shape, unique identities/paths, catalog
  order, supported paths, hashes and size quotas; missing manifests and changed
  document mismatches cannot seal. Published manifests resist extension, mutation,
  deletion and truncation. Scoped current-member reads require no provider IO.
  Migration coverage preserves existing snapshot evidence as version 0 without
  fabricating a manifest; resubmission publishes complete evidence instead of
  reusing a legacy snapshot. Outbox-failure coverage also verifies manifest
  rollback. Public browsing and verified discussion anchors from this complete
  manifest remain to be connected, along with all other unfinished full-spec
  requirements. The full backend run passes 650 tests with two existing
  performance measurements excluded; the three focused book cases also pass
  against the final guards. Workspace Clippy/formatting pass and the exported
  OpenAPI is unchanged. Migration 023 is applied locally; the rebuilt API reports
  ready and discussion history still requires authentication with no-store.

- CRLF front-matter correction: the unchanged-document source tests reproduced
  an existing LF-only delimiter parser returning `FRONT_MATTER_REQUIRED` for a
  valid CRLF document. Front matter now accepts exact LF/CRLF delimiter lines
  while preserving original bytes and body offsets, including mixed newline
  styles. Regression coverage verifies document/section anchor ranges, original
  source preservation, and rejection of malformed delimiter lines. The document
  engine suite passes, as do both focused front-matter cases and all 129 current
  application cases. Complete-book anchor integration remains separate work.

- Complete-book anchor source verification: a separate current-member resolver
  and bounded reader now derive opaque proofs from sealed complete-book entries,
  including unchanged documents. Entry identity, frozen repository/head/path,
  source byte count/blob/SHA-256 and stable document identity are checked before
  returning original document/section/line anchors. Current authority is checked
  around all successful asynchronous source boundaries and later proof reuse.
  Shared two-source capacity, deadlines, cancellation and provider backoff are
  preserved. Book entries do not authorize changed-file reads, and legacy
  snapshots return not-ready. Nine application cases and database source,
  binding and legacy cases cover the new path. Discussion write orchestration,
  persistence/API acceptance and document browsing/UI remain to be connected;
  the entire remaining specification stays active. The full backend run passes
  663 tests with two existing performance measurements excluded. Workspace
  Clippy/formatting pass; the exported OpenAPI is unchanged. The rebuilt local
  API is ready. This stage adds no migration or public route.

- Complete-book discussion creation: snapshot intents can now select a sealed
  book entry and document/section/line selection without supplying paths, refs,
  source or quotes. The shared orchestrator admits and audits source work,
  respects durable provider cooldown, and completes only with the exact actor,
  proposal, current scope, snapshot/fingerprint, head, entry and selection proof.
  Matching entry IDs across snapshots cannot replace the selected snapshot.
  Migration 024 binds immutable book origins to their manifest descriptors and
  preserves the existing merge barrier, audit/event atomicity and exact replay.
  Legacy snapshots without manifests return not-ready. History retains original
  context and outdated blockers without provider reads. OpenAPI/generated types
  and the discussion history UI now support plain-text book anchors. Public book
  browsing and the composer picker remain pending, together with all other
  unfinished full-spec requirements. The full backend run passes 670 tests with
  two existing performance measurements excluded; final focused discussion and
  legacy checks also pass. Workspace Clippy/formatting, all 451 frontend tests
  and the production build pass. Migration 024 is applied and verified locally;
  the rebuilt API is ready and discussion writes still require authentication
  with no-store responses.

- Paged complete-book browsing API: current members can read the sealed head-book
  descriptors, including unchanged documents, in catalog order through an
  actor-bound snapshot endpoint. Pages echo proposal/snapshot/fingerprint/head,
  enforce bounds and strict query fields, and distinguish legacy unavailability
  from an available empty book. Data remains pinned after proposal refs advance;
  reads need no provider IO and revoked sessions/scopes cannot read another page.
  OpenAPI and the generated typed client include the new contract. Database and
  HTTP coverage verify order, pagination, unchanged entries, scope, revocation,
  bounds and legacy behavior. Composer integration is the next stage; the full
  remaining specification stays active. The full backend run passes all 672
  tests with two existing performance measurements excluded; workspace Clippy
  and formatting pass. This endpoint adds no migration.

- Complete-book discussion picker: the shared review discussion panel now loads
  bounded document pages on demand, including unchanged documents. Readers get
  pinned reading links; writers can capture a document and select its complete
  source, stable section or original lines. Entry/snapshot context stays fixed
  across document paging and refresh, and only identity/selection intent is
  posted. Scope mismatches, detached entries and invalid paging/source metadata
  are rejected. Frozen exact retries and route/reload/logout/unload guards protect
  book drafts; actor/context changes and scope loss cancel reads and clear private
  state. All 461 frontend tests in 52 files and the production build pass, including
  request scope, evidence checks, reader behavior, capture/retry, legacy fallback,
  access loss and parent guards. Browser discovery still reports no connection,
  so physical keyboard/RTL/320px review remains pending. The full remaining
  specification stays active.

- Exact review-section indexing: a bounded source index now partitions original
  Markdown into preamble and uniquely marked sections without dropping protected,
  non-rendered or trailing content. Raw hashes and UTF-8 byte/line ranges retain
  CRLF and Unicode source exactly. Ambiguous identities and excessive section
  counts remain explicit errors for the caller's whole-file review path. Three
  new engine cases cover complete partitioning, alignment with existing anchors,
  code-fence markers, identity errors and limits. This index supplies neither
  read authority nor visit/approval evidence; the full goal remains active.

- Mandatory review requirement preparation: plans now identify changed stable
  sections with exact before/after source evidence and retain front matter,
  unsectioned content, file metadata, layout, catalog and media requirements.
  Missing section sides remain distinct from existing files. Unstructured or
  excessive sections and exhausted manifest budgets explicitly require whole-file
  review rather than losing changes; every changed file has a requirement.
  Plan fingerprint version 3 binds this complete set while preserving canonical
  actor/order/state-only stability. Six new application cases cover raw source,
  add/delete, metadata/layout, non-documents and limits; all 136 application cases
  pass. Persistence and visit/approval integration follow as separate stages.

- Durable mandatory review units: migration 025 and the fenced publisher seal
  the exact ordered requirement set with snapshot IDs/counts, unchanged source
  descriptors, stable section identities and bounded byte/line ranges. Every
  changed file must be represented. Missing or malformed evidence prevents
  publication; sealed units resist changes, extensions, deletion and truncation,
  and outbox failure rolls them back with the other evidence. Existing snapshots
  retain requirement version 0 without synthesized coverage; resubmission creates
  complete new evidence. Three new database cases cover publication, guards and
  migration/reuse, and the full backend run passes 684 tests with two existing
  performance measurements excluded. Final focused guards also pass. Visits,
  section decisions, current coverage reads/UI and required-check/merge integration
  remain unfinished; a requirement manifest alone supplies no approval authority.
  Workspace Clippy and formatting pass, and the exported OpenAPI remains unchanged.
  Migration 025 is applied locally; the rebuilt API passes readiness and retains
  authentication and no-store responses on review reads.

- Paged mandatory requirement API: current members can now read a sealed
  snapshot's exact ordered review units through an actor-bound endpoint without
  Git IO. Pages retain snapshot/fingerprint/head identity after proposal changes,
  bound query sizes and offsets, and distinguish unavailable legacy evidence
  from a complete manifest. Source bodies stay outside the response. OpenAPI and
  the generated Angular client expose the contract, including the section/file
  requirement variants and original source ranges. Database and HTTP cases cover
  exact paging, scope, actor mismatch, revocation, legacy behavior and read-only
  semantics. All 461 frontend tests and the production build pass; workspace
  Clippy and formatting pass. The rebuilt local API is ready and the new route
  requires authentication with no-store responses. No migration is added.
  The full backend run passes 686 tests with the same two performance
  measurements excluded. Visit receipts, section decisions and the coverage UI/check assembly
  remain unfinished; metadata reads do not count as review actions.

- Mandatory review item browsing: the review screen now loads the sealed list
  on demand in bounded pages, including section work, non-section content,
  ordering and complete-file requirements. It shows exact original source ranges
  and pins before/after document links to the sealed merge base/head. Missing
  sides and unavailable legacy evidence remain explicit. URL paging is independent
  of comparison/discussion drafts; actor/snapshot changes cancel reads and hide
  stale data, while access denial purges the parent scope. Source descriptors,
  ranges, counts and page identities are checked before rendering, paths render
  inertly, and timed-out reads require explicit retry. All 509 frontend tests in
  54 files and the production build pass. Browser discovery still reports no
  connection, so physical keyboard/RTL/320px verification remains pending. This
  list does not record visits or approvals; visit receipts, section decisions,
  actual coverage and required-check/merge integration remain unfinished.

- Exact required-source windows: an internal reader now re-derives sealed review
  requirements from the verified file pair before returning at most 64 KiB of
  original UTF-8 source per window. Whole-file fallbacks retain front matter and
  trailing/protected text; truncated spans with valid hashes are rejected. Opaque
  proofs retain actor/snapshot/fingerprint/source/range identity, use shared file
  cache/capacity/deadlines, and require fresh authority checks after later awaits.
  Six new application cases cover reconstruction, CRLF/Unicode, forged evidence,
  missing sides, invalid offsets, authority races, capacity and timeout recovery.
  The application OpenAPI feature now forwards the document-engine feature, so
  standalone application builds support the source-range schemas. Delivery,
  durable visit receipts and actual reviewer acknowledgement remain unfinished.
  All 142 application tests pass, along with workspace Clippy and formatting.

- Sealed-unit database authority: individual required items now resolve under
  current membership and the snapshot's exact repository/installation binding.
  The source reader can consume this authority with the existing shared file
  reader. Database coverage verifies actual text proof creation, stale proof
  rejection after proposal changes, immutable snapshot context, missing/foreign
  resources, repository rebinding, revoked access and legacy unavailability.
  This integration adds no migration and does not create visit/approval records;
  HTTP delivery and durable reviewer acknowledgement remain unfinished.
  The full backend run passes 693 tests with the same two performance measurements
  excluded; workspace Clippy and formatting pass. No API/runtime wiring or schema
  contract changes are part of these internal reader/authority stages.

- Durable source delivery and explicit acknowledgement: migration 026 separates
  quota-charged source attempts, verified window deliveries and immutable visits.
  The internal service checks current independent reviewer qualification and
  assignment before source IO and again under locked authority before publication.
  Failed reads count toward bounded quotas; provider cooldowns are shared with
  existing review/discussion paths. Deliveries retain exact metadata and window
  hashes without source bodies. Explicit acknowledgement binds reviewer, domain,
  snapshot/fingerprint, delivery and request nonce, and atomically records audit
  and event evidence. Exact retries reuse their receipt; expired unacknowledged
  deliveries, changed authority and nonce/intent conflicts are rejected. Eight
  database cases cover the lifecycle, races, quota/backoff, forgery and rollback.
  HTTP/UI integration, whole-unit coverage and section approvals remain unfinished;
  delivering source never records a visit or approval by itself.
  The full backend run passes 701 tests with the same two performance measurements
  excluded. Workspace Clippy, formatting and builds pass; the exported OpenAPI is
  unchanged. Migration 026 is applied locally, all three evidence tables exist,
  and the rebuilt API is ready with authenticated no-store review responses.

- Guarded source-delivery and acknowledgement HTTP API: qualified reviewers can
  request exact sealed source windows through a strict actor-bound GET, then
  explicitly acknowledge a delivery with a CSRF-protected bounded POST. Source
  reads record no visit automatically. New acknowledgements return 201, exact
  retries return the original 200 receipt, and expired unacknowledged deliveries
  return 410. Nonce/context conflicts, scope loss, quota/backoff and source
  verification failures have bounded no-store responses. Source factory
  configuration preserves shared capacity/cache and immutable bindings. OpenAPI,
  generated types and the Angular client expose the two separate operations.
  Eight HTTP cases cover lifecycle, authentication/CSRF, strict fields and body
  limits, expiry, replay, changed roles/heads, provider errors and mid-read access
  loss. Review UI controls, whole-unit coverage and section approvals remain
  unfinished; the approve-all warning remains conservative.
  The full backend run passes 709 tests with two existing performance measurements
  excluded. All 510 frontend tests in 54 files, workspace Clippy/formatting and
  both builds pass. The rebuilt local API is ready; source and acknowledgement
  routes require authentication and return no-store responses. No migration is
  added in this HTTP/client stage.

- Client source and acknowledgement evidence: the review client now validates
  captured actor/proposal/snapshot/fingerprint/domain, original source descriptors
  and ranges, UTF-8 window size/cursors and SHA-256 before exposing source.
  Complete windows also match their mandatory span hash. Visit receipts must
  match the exact frozen nonce, delivery and window, including valid recording
  time. Invalid, absent-side and non-text selections supply no recording intent.
  Twenty-three new evidence cases cover scope mismatch, shortened/non-progressing
  windows, Unicode safety, hashes, empty spans and receipt binding. This evidence
  layer supplies neither whole-unit coverage nor section approval authority.

- Captured source reading and explicit window acknowledgement UI: qualified
  domains from validated official-review history now enable raw-source controls
  in the required-item panel. Verified windows render as inert text with pinned
  context; source metadata remains visible and cursor navigation records nothing
  automatically. Explicit acknowledgement freezes one delivery/nonce, validates
  its exact receipt and retains uncertain outcomes for manual same-intent retry.
  Retry-After waits and delivery expiry never trigger automatic POSTs. Scope and
  identity changes purge private reads; scoped denial also clears the parent.
  Reload/logout/navigation/unload guards protect uncertain writes, while list
  paging/refresh preserves the captured source context. Reviewer-history reads
  safely return no eligibility before required child inputs are initialized.
  All 551 frontend tests in 57 files and the production build pass, including
  window evidence, state races, retry/expiry, cursor navigation, inert rendering
  and parent guards. Browser discovery still reports no connection, so physical
  keyboard/RTL/320px verification remains pending. Whole-unit coverage, media
  acknowledgements, section approvals and required-check/merge assembly remain
  unfinished; window acknowledgement alone supplies no approval authority.

- Exact server review coverage: acknowledged original byte ranges are now
  unioned per caller/domain/snapshot/fingerprint and mandatory source side.
  Duplicate, overlapping and empty-tail visits cannot hide unread gaps; all
  present sides must be viewed, while absent sides and unsupported media remain
  distinct. Summary counts cover the complete sealed set independently of bounded
  paging. Historical contexts stay pinned and legacy evidence stays unavailable.
  A scoped no-store GET and typed Angular client expose these read-only facts
  without Git IO or new visit/approval writes. Shared read eligibility preserves
  current membership and assignment checks without taking proposal update locks.
  Migration 027 adds the matching scope index. Five database cases cover union,
  sides, duplicates/gaps, domain/policy isolation and unsupported work; legacy
  migration checks also verify unknown coverage. Two HTTP cases cover real visit
  reads, strict bounds, session/actor/role/scope checks and revocation. Coverage UI,
  section approvals and required-check assembly remain unfinished; approve-all
  warnings remain conservative until decision integration is complete.
  The full backend run passes 716 tests with the same two performance measurements
  excluded. All 552 frontend tests, workspace Clippy/formatting and both builds
  pass. Migration 027 and its scope index are applied locally; the rebuilt API is
  ready and coverage reads require authentication with no-store responses.

- Client review coverage evidence: returned counts must match the captured
  actor, proposal, snapshot, fingerprint, head, assigned domain and exact ordered
  manifest page. Per-side absent, unsupported, unviewed, partial and viewed states
  are checked against the sealed source descriptors. Whole-unit completion must
  include every present side; global counts must remain possible given the
  displayed subset. Legacy unavailable coverage cannot become zero-of-zero
  completion. Nineteen evidence cases cover context, ordering, counts, assignment,
  unsupported work and historical/legacy reads. This layer grants no approval.

- Review coverage UI: an explicit control loads the caller's selected-domain
  server counts, per-side read states and whole-item completion. Global totals
  include off-page requirements; unsupported work stays unviewed. Captured source
  windows and uncertain acknowledgement bodies survive coverage refreshes. A
  verified receipt requests fresh counts without optimistic increments; closing
  the source pane does not trigger another read. Scope changes cancel stale
  requests, and access denial clears private source and parent evidence. An
  uncertain write retains its domain even when eligibility hints change; after
  resolution the selector returns to an eligible domain. All 590 frontend tests
  in 59 files and the production build pass, including 14 panel cases and five
  source/coverage integration cases. Browser discovery reports no connection, so
  physical keyboard/RTL/320px verification remains pending. Section approval,
  media acknowledgements and required-check assembly remain unfinished, and
  approve-all warnings stay conservative. The full specification goal remains
  active.

- Server-backed approve-all reading warnings: official-review history now reads
  acknowledged range coverage in its existing repeatable-read transaction. A
  shared database reader supplies both this calculation and the coverage API,
  preserving exact actor/domain/snapshot/fingerprint/source binding and global
  counts. The new `unviewed_domains` contract reports each eligible caller domain
  independently; the aggregate warning also remains true for an ineligible
  caller. Legacy evidence, unread gaps, incomplete sides and unsupported media
  retain warnings. This read performs no provider IO and creates no decision.
  Database cases cover domain/actor isolation and remaining media, with existing
  lifecycle, gap, policy and legacy cases extended for warning behavior. HTTP
  checks compare real visit coverage with history while preserving independent
  reviewer warnings. OpenAPI and generated client types include the domain list;
  client evidence rejects missing, duplicate, foreign-domain and inconsistent
  warning data. Section approval and merge authority remain separate work.

- Domain-specific approve-all warning UI: the decision form now warns only when
  the selected domain has unread or unknown server evidence. Complete read facts
  are labelled as of the last history read and remain separate from approval and
  merge authority. Manual history refresh replaces warning evidence without
  changing an explanation draft or posting a decision; failed refreshes hide old
  completion claims. An uncertain decision retains its captured domain after
  eligibility changes and shows unknown coverage for that domain. Eight client
  evidence cases and three UI cases cover the new contract, domain switching,
  validated refresh, unavailable reads and uncertain intent. All 718 backend tests
  pass with the same two performance measurements excluded; all 601 frontend
  tests and the production build pass. Workspace Clippy and formatting, and
  backend binary builds pass. The rebuilt local API is ready and anonymous
  decision-history reads return no-store authentication failures. Browser visual
  acceptance remains pending; section approvals, media acknowledgement support,
  required-check assembly and the rest of the full specification remain open.

- Individual review-item approval contracts: strict requests bind one nonce,
  fingerprint, domain and sealed mandatory unit. Separate receipt and paged status
  types include actor, snapshot, head, target and policy/configuration context;
  unavailable manifests stay distinct from complete approval. The contract test
  rejects malformed identities and caller-supplied actor/viewed/approved/source
  claims. These DTOs confer no eligibility or publication authority. Persistence,
  HTTP/UI integration and final-check assembly are separate stages.

- Guarded individual section/file approvals: migration 028 shares one original
  range-union function among coverage, warnings and individual approval guards.
  Immutable approval rows require a current qualified independent assignment,
  exact sealed unit/context and acknowledged coverage of every present side.
  Audit and outbox scope must match atomically; malformed closure evidence rolls
  back and durable event scope cannot be rewritten. The internal approval service
  serializes admission, applies per-reviewer/organization quotas and replays exact
  successful nonces without admitting changed intents. Bounded pages count distinct
  approved units across the full manifest, independently of page size and repeat
  actions. Historical records stay pinned; new policy snapshots inherit nothing
  even when unit IDs match, and legacy evidence stays unavailable. Nine database
  cases cover side completeness, added stable sections, unread gaps, replay races,
  domain/actor isolation, revocation, historical policy changes, paging, unsupported
  media, quotas and database/audit/event integrity. Existing legacy-migration tests
  also verify unknown approval state. This stage performs no provider IO, Git or
  proposal-state changes and creates no official decision. HTTP/UI controls and
  final required-check assembly remain unfinished; the full goal stays active.
  The full backend run passes 728 tests with the same two performance measurements
  excluded. Workspace Clippy/formatting and all backend binary builds pass. The
  public OpenAPI export remains unchanged at this internal stage. Migration 028
  is applied locally and the standard migrator reruns cleanly; the rebuilt API is
  ready and anonymous coverage reads remain authenticated no-store responses.

- Individual approval HTTP and typed client: a caller-bound no-store status GET
  and explicit POST now expose the guarded persistence service. Strict queries,
  bounded pages and 4 KiB bodies preserve captured fingerprint/domain/unit scope;
  POSTs require session actor, Origin and CSRF proof. Fresh approvals return 201,
  exact receipts replay with 200, unread/unknown/conflicting contexts have distinct
  409 outcomes, and quota/storage failures retain bounded retry responses. Six
  real HTTP cases cover lifecycle/concurrent replay, authentication/CSRF, strict
  inputs/paging, historical context and revocation, atomic failure and quota replay.
  Approvals still leave refs, proposal state and official decisions unchanged.
  OpenAPI, generated types and Angular methods expose separate status reads and
  immutable explicit intents. Review-panel controls and final-check assembly
  remain separate stages; the full specification goal stays active.
  The full backend run passes 734 tests with the same two performance measurements
  excluded. All backend binary builds and workspace Clippy/formatting pass. The
  local API is rebuilt and ready; anonymous approval-status reads return no-store
  authentication failures. No migration is added in this HTTP/client stage.

- Client individual-approval evidence: status pages and receipts now validate the
  captured actor, proposal, snapshot, fingerprint, head/target, policy/configuration
  and assigned domain. Ordered manifest IDs, paired approval IDs/UTC timestamps,
  distinct receipts and possible global counts prevent fabricated completion.
  Unsupported work stays unapproved; unavailable legacy and historical facts stay
  explicit. Receipt validation binds the exact frozen nonce and unit intent.
  Thirty-four evidence cases cover scope, ordering, counts, malformed receipts,
  known author/assignment mismatch, off-page totals and unsupported work. All 636
  frontend tests in 60 files and the production build pass. These validators are
  ready for the separate review-panel control and pending-intent stage; required
  checks and the rest of the full specification remain open.

- Captured individual approval state: status reads and explicit writes now have
  independent cancellation generations. A frozen actor/snapshot/domain/unit intent
  and original nonce survive list removal, paging, read failures and malformed or
  uncertain write outcomes. Only an explicit action posts; bounded timeouts and
  Retry-After never retry automatically. Current complete server coverage and a
  current unapproved status are required before preparing an intent. Verified
  receipts refresh counts without optimistic increments; contradictory status
  reads are rejected. Known rejections require fresh coverage before another
  intent, while scoped denial and identity loss purge private state immediately.
  Twenty-four controller cases cover races, intent preservation, evidence and
  timeout/retry behavior. Two source regression cases cover session-identity
  mismatch and a clock boundary that previously invented a delay for transport
  errors. Both controllers now sample the clock once when setting retry waits.
  Review-panel integration is a separate stage; the full goal remains active.

- Explicit individual approval UI: the required-item panel now opens personal
  status and coverage reads, then offers separate section/file approval actions
  only for current, fully read and unapproved server evidence. Counts and badges
  wait for validated status responses; read status alone never settles an uncertain
  request nonce. Captured unit/domain/version and the original body remain outside
  the paged list, alongside preserved source windows. Pending writes lock domain
  changes and sibling writes; eligibility hints cannot retarget an uncertain
  intent. Explicit close confirms abandonment. Reload/logout/exit/unload guards
  now cover approval intent while same-snapshot requirement paging stays usable.
  Source, coverage and approval access/identity failures purge sibling private
  evidence and the parent. Native controls have visible focus and 44px targets,
  with wrapping content and isolated source identifiers. Fourteen component cases
  and two route/guard cases cover explicit actions, source separation, off-page
  retry, eligibility changes, historical/unsupported work, account/privacy loss,
  guarded abandonment and nonce-specific confirmation. All 678 frontend tests in
  62 files and the production build pass. Browser discovery still has no connection,
  so physical keyboard/RTL/320px acceptance remains pending. Final required-check
  assembly, media acknowledgements and the remaining full specification stay open.

- Regular official approval coverage: migration 029 adds APPROVE as a distinct
  action from the explicit all-snapshot override. A shared scope-bound database
  function counts real distinct individual approvals against the complete sealed
  unit set, for official submission and readiness assembly. Regular approval
  requires every mandatory item in the selected actor/domain, a current positive
  base/UI context and fresh provider refs; coverage is checked before IO, after
  IO under locks, and by the insert guard. Empty optional explanations are allowed
  only for this regular action. Approve-all retains its required explanation and
  independent warning without inventing individual records. Four database cases
  cover subsets versus complete evidence, read-only visits, repeat counts, domain
  isolation, provider-boundary revocation, effective comments and direct insertion.
  An end-to-end HTTP case exercises all item approvals before a regular decision
  and exact replay; a contract case preserves explanation rules. Legacy migration
  reconstruction includes the new function. This supplies a missing readiness
  input; final evaluation/publication and blocker/question assembly remain open.
  The full backend run passes 740 tests with the same two performance measurements
  excluded. Workspace Clippy/formatting and all backend binary builds pass. The
  exported OpenAPI contract matches generated types. Migration 029 is applied
  locally and reruns cleanly; the rebuilt API is ready and decision history remains
  authenticated with no-store responses.

- Regular approval UI and readiness hints: the official form now separates regular
  approval after all individual items from the explicit all-changes action. The
  regular explanation is optional; other decisions keep required text. Validated
  domain-specific hints enable the regular action, with synchronous checks before
  posting and exact original-body retry after uncertainty. Known incomplete-item
  rejection removes regular availability without converting the action to an
  override. A verified item receipt refreshes official hints, retaining source
  selection and explanation drafts while formal submission is disabled during
  the read. Failed refreshes clear old readiness data. Six evidence cases, four
  form cases and a parent integration case cover the new contract and flow. All
  689 frontend tests in 62 files and the production build pass. Browser discovery
  still reports no connection, so physical keyboard/RTL/320px acceptance remains
  pending. Required-check assembly/publication, blocker/question integration,
  merge and the rest of the full specification remain unfinished; the goal stays
  active.

- Stored discussion readiness evidence: extracted a shared organization/proposal
  reader that takes the latest state of every thread, independently of paging,
  original snapshot and current creator membership. Unresolved blockers remain
  pending; a complete empty/resolved set passes this gate. The reader detects
  missing state as unknown, and discussion history now returns unavailable
  rather than a misleading zero. Regression cases exercise comment edits and
  tombstones, resolve/reopen, blocking toggles, revoked/disabled creators, foreign
  scope and an isolated incomplete-restore scenario. This is one readiness input;
  full evidence assembly, product questions, provider-check publication and merge
  remain open. The full backend run passes 744 tests, with the same two performance
  measurements ignored. Workspace Clippy with warnings denied, formatting and all
  backend binary builds pass. The rebuilt local API is ready; anonymous discussion
  reads remain authenticated with no-store responses.

- Effective official-decision evidence: added a bounded unpaged reader for exact
  snapshot pointers, separate from the twenty-entry history display. Frozen
  fingerprint/head/target/policy/configuration must match; current membership,
  qualification, assignment and independence are rechecked. Regular decisions
  require real complete individual approvals; explicit all-changes decisions stay
  distinct without fabricating item records. History uses this input in its
  repeatable-read transaction. Missing/mismatched pointers fail unavailable even
  outside the displayed page. The client accepts a server-invalid effective
  regular decision without inferring validity from eligibility. Three unit cases,
  two PostgreSQL scenarios and five client cases cover these distinctions. The
  focused run passes all 196 snapshot scenarios; all 694 frontend tests and the
  production build pass. OpenAPI and generated type documentation are synchronized.
  Full evaluator assembly, product questions, required-check publication and merge
  remain unfinished. Full backend regression passes 749 tests with the same two
  performance measurements ignored. Clippy with warnings denied, formatting and
  backend binary builds pass. The rebuilt API is ready, and anonymous decision
  history remains authenticated with no-store responses.

- Stored readiness assembly: `PgReviewReadiness` now loads frozen assignments,
  current qualified memberships and effective decisions in one authorized
  repeatable-read transaction, then invokes the shared domain policy evaluator.
  Real individual approvals and the explicit whole-snapshot override stay
  separate. Base state, sealed content/file evidence, compatible media receipts
  and every latest blocking discussion feed their own gates. Lost evidence does
  not pass; outdated blockers survive until explicit resolution, and comments do
  not clear a change-request veto. Product-question evidence remains unknown and
  provider refs remain explicitly unverified, preventing a false success. Four
  PostgreSQL scenarios and a coverage aggregation case pass. This read performs
  no provider IO, state transition or check publication. Product questions, fresh
  provider evaluation, final APPROVED state, publication and merge remain open.

- Stored readiness API and typed client: added the authenticated, actor-bound GET
  on each proposal snapshot, with strict empty query shape, organization-scoped
  reads, no-store responses and retry guidance on unavailable evidence. The
  response names its immutable context, reports gate issues and explicitly says
  provider refs are unverified. HTTP cases cover an otherwise complete approval
  pair remaining pending, no provider IO/audit/state writes, foreign scope, lost
  identity and forged query evidence. The client encodes IDs and sends only the
  captured actor, never gate results. OpenAPI/generated types are synchronized.
  All 756 backend tests pass with two existing performance measurements ignored;
  all 695 frontend tests in 62 files and the production build pass. Clippy with
  warnings denied, formatting, all backend binaries and exact OpenAPI export
  comparison pass. The rebuilt API is ready and the new route rejects anonymous
  reads with no-store. Product-question storage, fresh-provider evaluation, the
  required-check publisher, final approval state, merge and remaining full-spec
  requirements stay open.

- Product-question lifecycle: introduced OPEN/PROPOSED/DECIDED business state
  separate from formal snapshot approvals. Supplied human/imported answers are
  never automatically decided, even for a Product-qualified caller. An explicit
  current qualified Product action decides an answer; Product authority is also
  required to remove blocking status. Creator/Product reopening and safe merging
  transitions preserve those distinctions. Text retains original bytes with
  Unicode bounds and blank/NUL rejection. Five domain cases and domain Clippy
  pass. Persistence, transport, importer/UI and readiness integration remain open;
  question evidence is still unknown in the readiness report.

- Product-question persistence: migration 030 adds immutable recorded origins and
  versioned OPEN/PROPOSE/DECIDE/REOPEN/SET_BLOCKING revisions. Database guards
  independently enforce current Product qualification, exact decider identity,
  source answers remaining unapproved, scope/version checks and the merge barrier.
  Revision/origin changes, silent question-text replacement and event rewriting
  are rejected. Each revision requires an atomic exact audit/outbox pair; failed
  writes leave no partial question. Actor and organization quotas serialize on
  admission. Seven focused PostgreSQL cases pass, including concurrent versions,
  current-role/activity loss, imported answers, Unicode limits, rollback, merge
  safety and shared organization quota/isolation. The full backend regression
  before the additional organization-quota case passes 767 tests with the same
  two performance measurements ignored. Workspace Clippy, formatting, backend
  binary builds and unchanged OpenAPI export comparison pass. Migration 030 is
  applied locally and reruns cleanly; the existing API remains ready. Authorized
  question read/write orchestration, API, verified importer provenance, UI and
  readiness integration remain open. Schema availability alone does not clear
  the readiness report's unknown question gate; the full goal stays active.

- Authorized Product-question service: added manual create/change intents without
  actor, source or approval claims and a transaction-scoped `PgProductQuestions`
  service. Current membership/action authority is checked before exact receipt
  replay; changed nonce intents fail, optimistic versions prevent lost updates,
  and every new revision commits with its exact audit/outbox pair. Manual answers
  remain proposals. Shared question pages and append-only history use bounded
  stable cursors, current permission hints and original recorded context; blocker
  counts cover all questions and missing state fails unavailable. Four focused
  service scenarios pass, covering concurrent replay/version races, rollback and
  retry, role loss, imported/outdated origins, paging and history retention. HTTP,
  typed transport and readiness wiring follow as the next separately committed
  stage; verified bundle import and question UI remain open.

- Product-question HTTP/client and readiness integration: exposed actor-bound,
  no-store list/history and Origin/XSRF-protected create/change endpoints, with
  strict bodies, bounded payloads, known conflict/authority errors and retry
  guidance. The typed client encodes captured identities and preserves write
  intents. Stored readiness now reads every latest question revision: complete
  empty/nonblocking/decided sets pass this gate, proposed/open blockers remain
  pending, and missing state remains unknown. Outdated origins and creator access
  loss never hide blockers. Four HTTP scenarios and a readiness lifecycle case
  cover authority, replay, failed-write recovery, proposal/tenant identity and
  actual gate changes without Git IO or official votes. All 777 backend tests
  pass with the same two performance measurements ignored; all 696 frontend tests
  in 63 files and production builds pass. The first frontend run encountered
  simultaneous timeout gaps in unchanged suites; an unchanged-timeout rerun passed.
  Clippy with warnings denied, formatting, backend builds and exact OpenAPI export
  comparison pass; generated types are synchronized. The rebuilt API is ready
  and anonymous question reads remain authenticated/no-store. The question UI,
  verified importer, fresh-provider verification, required-check publisher, final
  approval/merge and remaining full-spec requirements remain open.

- Product-question evidence and stored-readiness presentation: added strict client
  validation of scoped questions, contiguous revision pages, explicit Product
  attribution and exact action receipts. A separate lazy readiness component
  binds results to the selected snapshot and actor, rejects invented success or
  provider verification, clears failed refreshes and cancels superseded reads.
  Synthetic fixtures cover imported suggestions without granting approval.
  The complete frontend suite passes 742 tests in 66 files and the production
  build passes. Physical keyboard, visual RTL and 320px acceptance remain open;
  browser discovery returned no available browser.

- Product-question interface and review-page integration: added proposal-level
  create/propose/decide/reopen/blocking forms, imported-answer warnings, recorded
  context and paged immutable history. Drafts retain text across stale-version
  failures and require explicit version adoption. Uncertain results preserve the
  exact nonce/body for manual retry, honor Retry-After without automatic writes,
  and cannot be acknowledged by a history read. Account changes hide private
  content immediately; navigation, reload, logout and unload guard pending work.
  Validated question/discussion/official-review receipts refresh an already-open
  stored-readiness panel. Questions remain usable before any shared snapshot.
  All 742 frontend tests in 66 files and the production build pass. No backend
  behavior changed in this stage. Physical UI acceptance, verified bundle import,
  fresh-provider readiness, required-check publication, final approval/merge and
  the remaining full specification stay open.

- Fresh provider-backed readiness: added an internal read-only evaluator that
  binds the exact authorized repository/installation, reads proposal/main refs,
  verifies the snapshot merge base and rereads refs before returning. Independent
  repeatable-read captures recheck access and binding after connection and IO,
  then assemble latest reviewer authority, effective votes and all blockers.
  No transaction spans provider work; two concurrent reads per service instance
  and a 30-second deadline bound the work. Five PostgreSQL scenarios cover
  positive/pending outcomes without state/audit writes, changed refs/base and
  movement during base calculation, provider retry errors, connection rebinding,
  reviewer revocation and actor revocation suppressing provider diagnostics.
  All 782 backend tests pass with the same two performance tests ignored; Clippy
  with warnings denied and formatting pass. No migration or HTTP contract changes
  were needed. The stored endpoint/UI retain their unverified semantics. Required
  check publication/enforcement, final APPROVED state, serialized merge, physical
  UI acceptance and the remaining full specification stay open.

- GitHub required-check capability: added typed repository/App/head-bound check
  reads, bounded all-evaluation listing, pending-only creation and preflighted
  completion/invalidation updates. Canonical operation UUIDs support later
  reconciliation without claiming provider-side POST idempotency. Every receipt
  verifies name, head, App, operation, status and fixed content-free output;
  malformed or substituted write responses remain uncertain and are never
  automatically retried. Neutral/skipped/cancelled outcomes cannot count as
  success, and a completed run cannot be reset to pending without explicit
  invalidation/new journaled creation. The existing one-repository installation
  token's checks-write permission is now asserted in its contract test. All 36
  adapter tests and all 328 workspace library tests pass; workspace Clippy with
  warnings denied and formatting pass. The first library invocation omitted the
  database environment required by an existing infrastructure test; the corrected
  invocation passes. No HTTP, migration or frontend behavior changed. Durable
  worker publication/reconciliation, native required-check enforcement, final
  APPROVED/merge and the remaining full specification stay open.

- Check publication/revocation intent contract: added immutable scoped intents
  whose canonical hashes bind all identities, numeric connection/App settings,
  refs, versions, evidence/authority proofs, result and readiness report. Only
  consistent provider-verified reports create evaluation intents. Restoration
  rejects substitutions, while explicit revocation targets the original run and
  provider operation under a distinct new journal operation and can only fail it.
  Recovery requires exact create/update phase evidence and complete bounded
  discovery; absence after a started write never creates another POST. Duplicate,
  foreign, premature or oversized provider evidence cannot prove completion.
  The dedicated check-provider factory now uses the existing frozen numeric
  token-selection path, with malformed/moved/deleted repository and missing-key
  cases verified without unsafe provider fallback. Nine application contract
  cases cover these behaviors. All 337 workspace library tests pass; workspace
  Clippy with warnings denied and formatting pass. There is no persistence or
  runtime publisher yet: database journal/fencing, worker reconciliation, native
  enforcement, final APPROVED/merge and the remaining full specification remain
  open. No migration, HTTP contract or frontend behavior changed in this stage.

- Durable required-check schema: migration 031 adds separately fenced immutable
  intents, CREATE/UPDATE start markers, adopted run identities and final receipts.
  A configured numeric App, exact snapshot/connection, current role/context and
  reserved audit/outbox pair are required for admission. Started writes survive
  lease expiry and cannot be erased, failed or reset; reclaimed attempts cannot
  complete with an old fence. Known runs remain recordable after actor/context
  changes, but new writes and publication are blocked. Maintainer/Admin revocation
  can fail its original bound run after closure. Completion commits its receipt,
  job/operation outcome and separate audit/outbox pair together. Generic workers
  exclude these jobs. Six PostgreSQL contract cases verify rollback, immutable
  events/history, disabled/mismatched App settings, role loss, stale metadata,
  same-owner attempt reclaim and explicit revocation. All 807 backend tests pass
  with the same two performance tests ignored; workspace Clippy with warnings
  denied, formatting and all runtime binary builds pass. The OpenAPI export is
  unchanged. Migration 031 is applied locally and reruns cleanly; the existing API
  remains ready. Admission service, recovery/supersession, worker publication,
  administrator setup/native enforcement, final APPROVED/merge and the remaining
  full specification stay open. Schema availability alone grants no publication
  or merge authority.

- Evaluation admission for required checks: added `PgReviewChecks` to resolve
  current server scope, read exact provider refs, capture consistent readiness
  and atomically reserve the canonical operation/job/intent/audit/outbox. A private
  evidence digest binds actor/reviewer qualifications, effective decisions and
  coverage, App/connection settings, immutable snapshot facts and append counters
  for questions/discussions/reviews/coverage. Final locked rechecks reject changes
  even when visible policy issues are identical. Provider IO holds no transaction.
  Current action authority precedes exact replay; replay restores the original
  intent/job without another Git read or quota charge, including after closure.
  Identical concurrent calls win once; new operations respect the active lane
  and serialized actor/organization admission quotas. Seven PostgreSQL scenarios
  verify real pending/success inputs without votes or publication, scope/role/App
  and provider failures, rollback/retry, concurrent replay, role loss during IO,
  final-boundary qualification changes and distinct question revision evidence
  under equal conclusions. All 814 backend tests pass with the same two ignored
  performance tests; workspace Clippy with warnings denied, formatting and all
  runtime binary builds pass. The OpenAPI export is unchanged and the existing
  local API remains ready.
  Stored readiness and HTTP types remain unchanged. Invalidation admission,
  lease/write/reconciliation service, recovery/supersession, runtime worker/native
  enforcement, final APPROVED/merge and the remaining full specification stay
  open. A reservation is not a published check or merge permission.

- Leased check-journal execution: added dedicated claim/reclaim, renewal, phase
  observation, fresh-policy/ref checks, single-use CREATE/UPDATE start markers,
  known-run adoption, atomic completion and retry/exhaustion handling. Every
  mutation/result checks current authority and the owner/attempt/deadline fence;
  known identities remain recordable after revocation without permitting another
  write. Complete bounded observations reject duplicate/substituted runs. An
  exact committed receipt can be observed again by its original completing frame
  without another Git call; stale attempts and damaged binding/phase chains are
  rejected. Started effects remain UNKNOWN through deferral/exhaustion and are
  never rearmed. Persistent connection cooldown is separate from job retry and
  also prevents new admission reads. Nine PostgreSQL scenarios with typed provider
  observations verify these boundaries, including same-owner reclaim, role/ref/
  question-proof changes, cooldown, exhaustion, audit rollback and receipt replay.
  All 823 backend tests pass with the same two performance tests ignored;
  workspace Clippy with warnings denied, formatting and all runtime binary builds
  pass. The OpenAPI export remains unchanged and the existing local API is ready.
  No Check Run HTTP mutation is issued by these primitives and no proposal is
  approved or merged. HTTP worker/dispatcher integration, invalidation admission,
  recovery/supersession, administrator/native enforcement, final APPROVED/merge
  and the remaining full specification stay open.

- Runtime Check Run publication: connected the bound provider capability to the
  durable journal with a dedicated API worker. It exhausts bounded discovery,
  reads the exact owned run, journals each write once, adopts creation receipts,
  updates the frozen result and observes completion under fresh policy/ref and
  lease fences. Lost responses resume through observation without duplicate POST
  or PATCH. Provider IO renews leases; journal transactions never compete with
  their own heartbeat. Shutdown preserves markers for fenced recovery. Fixed
  error codes, bounded retries and shared persistent provider cooldown retain
  uncertainty without exposing content. Ten PostgreSQL worker scenarios verify
  pending/success publication without approving/merging, lost responses and
  apparent absence, malformed/foreign/duplicate discovery, authority changes,
  ref changes after writes, cooldown, shutdown and long-IO lease renewal.
  All 833 backend tests pass with the same two performance tests ignored;
  workspace Clippy with warnings denied, formatting and all runtime binary builds
  pass. The OpenAPI export is unchanged and the existing local API remains ready.
  `REVIEW_CHECK_WORKER_TIMEOUT_SECONDS` defaults to 120 (30–900 allowed).
  Tests use validated provider doubles plus the existing local HTTP adapter
  suite; real GitHub acceptance is still pending. Automatic dispatch/invalidation,
  invalidation admission, recovery/supersession, administrator/native enforcement,
  final APPROVED/merge and the remaining full specification stay open.

- Explicit required-check invalidation admission: `PgReviewChecks::invalidate`
  requires current Maintainer/Admin authority and resolves an original evaluation
  and its exact adopted run from immutable journal data. Its new canonical intent
  retains the original head/App/provider operation and can only publish failure,
  including after closure, changed refs/policy or loss of the original publisher.
  No old approval or Git-ref read is needed. Shared atomic reservation code keeps
  operation/job/intent/audit/outbox consistent for both intent purposes. Exact
  replay checks current privilege and restores the same job/hash without charging
  quota; actor, resource, target, reason and purpose substitutions are rejected.
  New work respects the shared actor/organization quotas, connection cooldown and
  active lane. Twelve PostgreSQL scenarios cover worker publication after closure,
  disabled original publishers, lost failure responses without another PATCH,
  role/binding/tenant/target rejection, concurrent replay, audit rollback, quota
  exhaustion, cooldown, authority loss while waiting for a lock and preservation
  of unresolved started work. All 845 backend tests pass with the same two
  performance tests ignored; workspace Clippy with warnings denied, formatting
  and all runtime binary builds pass. The OpenAPI export is unchanged and the
  existing local API remains ready. No migration or HTTP contract changed.
  The reason records an explicit operator rationale; automatic policy-event
  invalidation, recovery/supersession, admin workflow/native enforcement, final
  APPROVED/merge, real GitHub acceptance and the remaining full specification
  remain open.

- Bounded check-job recovery: migration 032 and `PgReviewChecks::recover` let a
  current Admin extend the same failed job's attempt ceiling by eight using an
  exact operation/hash/request frame. The original actor, intent, markers and
  provider identity stay unchanged. Unstarted retry requires current original
  authority/local evidence; started recovery retains UNKNOWN and resumes only its
  recorded phase. Recovery grants no replacement publication authority. Attempts
  remain monotonic and old leases stay fenced. The recovery row, queue/budget,
  operation state and separate audit/outbox pair commit atomically; schema guards
  reject reopening/budget changes without that same-transaction receipt. Exact
  replay restores its accepted mode/budget without another charge, while new
  recovery respects the active lane, shared connection cooldown and separate
  two-per-admin/twelve-per-organization ten-minute limits. Ten PostgreSQL cases
  verify both modes, genuine exhaustion followed by attempt nine without another
  create, negative invalidation recovery, revoked authority, exact/concurrent
  replay, actor/org quotas, binding changes, audit/event rollback, immutable
  records and direct SQL attempts to bypass the recovery fence. All 855 backend
  tests pass with the same two performance tests ignored; workspace Clippy with
  warnings denied, formatting and all runtime binary builds pass. OpenAPI remains
  unchanged. Migration 032 is applied locally, verified in the migration ledger,
  and reruns cleanly; the existing API remains ready. Automatic invalidation,
  stale-operation supersession/resolution, administrator HTTP/UI workflow, native
  enforcement, final APPROVED/merge, real GitHub acceptance and the remaining full
  specification stay open.

- Administrator check-operation HTTP workflow: added authenticated, actor-bound
  journal status and explicit recovery routes for an exact proposal/operation.
  Status requires current Admin authority, returns only bounded metadata and the
  canonical hash, and explicitly sets provider_verified=false. It performs no
  provider calls, claims or writes, excludes private job IDs and refuses malformed
  error metadata. Recovery uses the existing Origin/CSRF checks, a 1 KiB body and
  request UUID/hash framing; actor/result overrides and extra query/body fields
  are rejected. Accepted receipts point to the authorized status URL and retain
  the original operator window on exact replay. Fixed errors distinguish current
  authority/context, active/completed work, idempotency, recovery quotas and
  provider cooldown; cooldown keeps its remaining Retry-After. Six PostgreSQL
  HTTP scenarios cover both modes, no-store/read-only status, tenant/actor/role
  changes, malformed/private metadata, CSRF/origin/body rejection, exact replay,
  busy work, quota and cooldown without another marker or provider read.
  All 861 backend tests pass with the same two performance tests ignored;
  workspace Clippy with warnings denied, formatting and all runtime binary builds
  pass. OpenAPI is exported and matches the runtime contract, its TypeScript
  schema is regenerated, and the Angular production build passes. No migration
  changed. Automatic invalidation, stale-operation resolution, administrator UI
  and operation discovery, native enforcement, final APPROVED/merge, real GitHub
  acceptance and the remaining full specification stay open.

- Bounded administrator check-operation discovery: added a read-only proposal
  history endpoint with default 20/maximum 50 records and immutable creation/UUID
  keyset ordering. Cursors must belong to the same organization/proposal. The
  page shares the current Admin authorization and canonical status validation;
  malformed rows cannot return a partial page. Item/page organization identity
  lets clients bind the actual resource membership. No provider observation,
  admission, claim or mutation occurs. Two additional PostgreSQL HTTP cases
  verify ordering/pagination, empty history, role loss, limits, forged/foreign
  cursors and unchanged provider/audit counters. All 863 backend tests pass with
  the same two performance tests ignored; workspace Clippy with warnings denied,
  formatting and runtime binary builds pass. OpenAPI is exported and its
  TypeScript schema regenerated. No migration changed. The administrator UI and
  the remaining full specification continue in the next stage.

- Administrator check-operation page: added `/changes/:id/review/checks`, linked
  from proposal detail for administrator profiles, with cursor/operation URLs,
  bounded discovery, exact selection, recorded status and explicit recovery.
  Actual organization membership and actor/scope are checked before rendering or
  acting; backend authorization remains authoritative. Runtime validators reject
  mixed identities, contradictory phases/results, malformed counters and cursors.
  A frozen in-memory request survives timeout/lost/unverified responses for manual
  exact retry, including later budget/phase advances by another operator. Refresh
  only observes; cooldown timers never POST. Account/role loss purges private
  data, obsolete reads are cancelled and synchronous guards prevent an action
  before reactive cleanup. Route/query navigation, logout and unload guard an
  unconfirmed recovery. Operation URLs restore reads only. Labelled Hebrew
  controls, focus outlines, LTR-isolated IDs and wrapping layouts support narrow
  screens; recorded publication remains distinct from live provider/merge proof.
  Sixty-nine focused transport/evidence/router scenarios cover these boundaries.
  All 811 frontend tests pass and the Angular production build passes. The final
  combined workspace also passes all 863 backend tests (same two performance
  tests ignored), Clippy with warnings denied, formatting, runtime builds and
  exact OpenAPI export comparison. No migration changed. Browser setup/selection
  returned no available browser and discovery returned an empty list; physical
  keyboard, visual RTL and 320px acceptance remain unverified. Automatic
  invalidation, stale-operation resolution, native enforcement, final APPROVED/
  merge, real GitHub acceptance and the remaining full specification stay open.

- Automatic check admission from saved review snapshots: migration 033 adds an
  independent, durable per-event dispatcher with bounded owner/attempt leases,
  retry deadlines, immutable source associations and exact audit receipts. One
  dispatcher runs in the API. It verifies the canonical succeeded submission
  provenance, then rechecks the original publisher's current authority, configured
  App, private policy evidence, current refs, quotas and active lane. Provider
  reads hold no database transaction or source-event lock. Source-bound check
  admission and ENQUEUED acknowledgement commit together; a missing audit rolls
  both back. PR delivery keeps its independent sent_at marker and either consumer
  can run first. Invalid sources are quarantined, superseded snapshots skip, and
  transient failures retain timed retries and shared provider cooldown. Expired
  attempts can be reclaimed without granting stale owners admission authority;
  shutdown preserves the lease for recovery. Eleven new PostgreSQL scenarios
  cover these boundaries, including end-to-end publication through the existing
  check worker without approving or merging a proposal. All 874 backend tests
  pass with the same two performance tests ignored; workspace Clippy with
  warnings denied, formatting, all runtime binary builds and exact OpenAPI
  export comparison pass. Migration 033 is applied locally, its table/indexes
  and ledger entry are verified, and migration reruns cleanly. The existing API
  remains ready; it has not been restarted to load this new dispatcher. Subsequent review,
  coverage and blocker events, automatic negative invalidation, stale-operation
  resolution, native enforcement, final APPROVED/merge, real GitHub/OIDC acceptance
  and the remaining full specification stay open.

- Automatic check refresh after review evidence: migration 034 extends the
  existing independently leased dispatcher to official decisions, explicit source
  acknowledgements and individual section approvals. A canonical database
  verifier resolves the original reviewer only from the exact immutable source
  record, event ID, payload, organization/proposal and matching audit; copied or
  forged envelopes grant no authority. Admission and publication retain all
  current-actor, ref, policy, source, quota and lease checks. Fresh independent
  votes can advance pending to success and a later request for changes to failure.
  Each event has its own operation and provider run; discovery includes earlier
  runs without borrowing their outcome. Visits/section approvals do not approve
  the proposal. Busy events retain timed retries, and stale unstarted work stops
  without provider writes so the next due evaluation can enter the lane. Six new
  PostgreSQL scenarios exercise those transitions, authentic visit/approval
  delivery, forged source rejection, actor loss/supersession, direct SQL actor
  substitution under a live lease and retry after lane release. All 880 backend
  tests pass with the same two performance tests ignored; workspace Clippy with
  warnings denied, formatting, runtime builds and exact OpenAPI export comparison
  pass. Migration 034 is applied locally, its ledger entry, verifier and index
  are verified, and reruns cleanly. The existing API remains ready but has not
  been restarted to load the updated dispatcher. Browser discovery still returns
  no connected browser; physical accessibility/RTL/narrow-screen acceptance is
  unverified. Discussion and
  product-question events, automatic policy/authority/ref invalidation, started
  stale-operation resolution, native enforcement, final APPROVED/merge, real
  GitHub/OIDC acceptance and the remaining full specification stay open.

- Automatic check refresh after discussion and product-question changes:
  migration 035 verifies immutable revision/event/audit provenance for both
  proposal-level event types. Each attempt resolves the active snapshot, retains
  its observed snapshot during provider IO and freezes that exact source at
  admission with the existing lease and current-context fences. SQL admission
  checks the same active snapshot; event-owned actor/snapshot/result overrides
  grant no authority. Old anchored discussions still block the current snapshot.
  Open/reopened blockers and proposed answers keep checks pending; tombstoning a
  message does not resolve its thread. Explicit resolution, Product decisions or
  permitted nonblocking changes restore success only with all other gates met.
  Backed events without an active snapshot skip without provider IO, and later
  snapshot publication evaluates all proposal blockers. Loss of the active
  snapshot during reads cannot admit stale proof. A returned provider throttle
  keeps cooldown on the observed connection if binding changes before delivery
  acknowledgement. Private bodies/answers remain outside dispatch payloads,
  logs and fixed check output. Eight new PostgreSQL scenarios cover these
  boundaries, including a full configuration change/new snapshot with an old
  anchored blocker, forged and foreign envelopes, actor loss, read races and the
  cooldown acknowledgement race. All 888 backend tests pass with the same two
  performance tests ignored. Workspace Clippy with warnings denied, formatting,
  runtime binary builds and exact OpenAPI comparison pass. Migration 035 is
  applied locally; its ledger entry, actor/snapshot verifiers and event index are
  verified, and migration reruns cleanly. The existing API remains ready but has
  not been restarted to load this dispatcher. Browser discovery still returns no
  connected browser, so physical accessibility/RTL/narrow-screen acceptance stays
  unverified. Automatic policy/authority/ref invalidation,
  started stale-operation resolution, native enforcement, final APPROVED/merge,
  real GitHub/OIDC acceptance and the remaining full specification stay open.

- Local runtime refresh (2026-11-30): gracefully replaced the API process started
  on November 25 with the current compiled binary after verifying its owned
  loopback listener, working directory, development mode, local database and
  public origin. The existing environment was preserved in memory; no secret
  values were printed or written to a restart file. Migration 035 was already
  applied, and there were no pending/uncertain Git operations or supported review
  events in the local database. The new process reports ready at
  `127.0.0.1:3000`, with exactly one review-check worker, one check dispatcher and
  one PR dispatcher. The check-history route returns JSON with HTTP 401 without
  a session, and startup/idle observation reports no warnings or errors. This
  loads the committed check dispatchers into the local preview; real GitHub/OIDC
  integration, physical browser acceptance and the remaining specification still
  need verification and implementation.

- Failure-only system publisher contract: replaced the check source's implicit
  human actor with an explicit `CheckPublisher` identity. Existing admission,
  invalidation, journal reads, fresh checks and audit writes use its human-user
  projection. A system identity names a revocation proof UUID, has its own hash
  namespace and can only construct/restore an invalidation of an exact known
  run/provider operation with failure. It cannot evaluate readiness, create a run
  or publish pending/success, and neither publisher kind accepts a nil identity.
  Golden hashes captured before this change verify that existing human
  evaluation/invalidation records retain their canonical identity. Five new
  application scenarios cover those compatibility and capability constraints.
  The current reservation path explicitly rejects system publishers before any
  database write. Automatic invalidation still requires a durable proof journal,
  database authorization, dispatch and recovery integration; it is not enabled by
  this type change. All 893 backend tests pass with the same two performance
  tests ignored; workspace Clippy with warnings denied, formatting, runtime
  binary builds and exact OpenAPI comparison pass. No migration or HTTP contract
  changed. The local API was gracefully reloaded with its existing development
  environment and is ready with the expected workers/dispatchers; check history
  still requires authentication, and startup reports no warnings/errors. The
  durable proof journal, automatic invalidation and the full remaining
  specification stay open.

- Durable actor-free check revocation journal: migration 036 permits a system
  publisher only through a matching immutable negative proof and atomic
  operation/job/intent/audit/outbox admission. The server-only `revoke_stale`
  method accepts a target evaluation and derives current local reasons itself:
  policy, recorded refs, proposal version/snapshot/state, lost publisher or
  reviewer eligibility, change requests and unresolved blockers. It freezes the
  original known run and entire source while storing bounded metadata/counts;
  private bodies/answers remain excluded. Concurrent calls share one permanent
  proof per target. Human restoration does not revive that old check, human
  callers cannot alias its system operation, and other Git operation kinds keep
  their non-null actor requirement. Registered binding, shared organization quota,
  cooldown, active lane and owner/attempt fencing still apply; UNKNOWN work is
  not discarded. Existing worker execution, administrator history and both
  recovery modes support system operations without transferring authority to
  the human operator. Ten new PostgreSQL scenarios exercise current-fact
  derivation, actor-free exact-run failure, SQL forgery/immutability, concurrent
  replay, incomplete-audit rollback, lost PATCH recovery and shared cooldown.
  All 89 focused check integration tests pass, followed by all 903 backend tests
  with the same two performance tests ignored. Workspace Clippy with warnings
  denied, formatting, runtime binary builds and exact OpenAPI comparison pass.
  Migration 036 is applied locally; the ledger entry, proof/verifier functions
  and validated actor constraints are verified, and migration reruns cleanly.
  The API was gracefully reloaded with its existing development environment,
  reports ready with the expected workers, and still requires authentication for
  check history; startup reports no warnings/errors. Automatic change delivery,
  historical authority invalidation through revoke/restore, provider-only ref
  observation, stale-operation resolution, native enforcement, final merge,
  real GitHub/OIDC acceptance and the remaining full specification stay open.

- Durable per-subject review authority: migration 037 records membership versions
  per organization/user and account-status versions. Membership history survives
  deletion/rejoining, and guarded transitions prevent manual resets. Equivalent
  domain sets and cosmetic updates preserve versions; rolled-back changes and
  unrelated organizations/members do not affect this proposal. Positive formal
  votes and individual approvals carry server-stamped versions, so restored access
  cannot revive earlier approvals. Negative change requests remain effective.
  Historical nonce replay only observes its receipt; an interrupted formal vote
  cannot reuse its old nonce after a version change. Fresh explicit individual
  approval can reuse source views for identical content. Check sources capture
  sorted relevant publisher/reviewer versions, with an empty baseline preserving
  legacy canonical hashes. Admission, fresh verification, worker publication and
  recovery reject old positive scope; system revocation derives durable negative
  evidence even after permissions are restored. Nine PostgreSQL scenarios and two
  application scenarios cover these behaviors. All 914 backend tests pass with
  the same two performance tests ignored. Updated HTTP recovery and SQL migration
  fixtures retain their original scope checks under the new authority contract.
  Workspace Clippy with warnings
  denied, formatting, runtime binary builds and exact OpenAPI comparison pass.
  Migration 037 is applied locally and reruns cleanly; its ledger/functions and
  membership backfill are verified. The development API was gracefully reloaded
  with its existing environment, reports ready with the expected workers, and
  still requires authentication for check history. Automatic revocation dispatch,
  provider-only ref observation, stale-operation resolution, native enforcement,
  final merge and the remaining full specification stay open.

- Automatic local check revocation: migration 038 adds operational per-target
  retry backoff and candidate/failure indexes. A separate API background
  dispatcher polls completed pending/success evaluations with a known run and
  current negative database facts, then calls the existing server-derived proof
  admission. It performs no provider reads/writes and accepts no human actor or
  client-supplied reason. The existing check worker publishes the exact-run
  failure. Candidate selection skips active/UNKNOWN lanes, full organizations,
  shared connection cooldowns, changed bindings, existing proofs and recorded
  failures; admission rechecks recorded failures under the proposal lock too.
  Concurrent polling/restarts share the one permanent proof/job. An audit failure
  rolls back the entire authority journal, while durable retry backoff lets other
  work proceed. Shutdown cancels blocked admission without detached work. Nine
  PostgreSQL scenarios cover these cases, rapid revoke/restore, recorded policy
  and target changes, pending/success runs and human failure observation.
  All 923 backend tests pass with the same two performance tests ignored.
  Workspace Clippy with warnings denied, formatting, runtime binary builds and
  exact OpenAPI comparison pass. Migration 038 is applied locally, its retry table
  and indexes are verified, and migration reruns cleanly.
  The API was gracefully reloaded with its existing development environment and
  reports ready with one revocation dispatcher alongside the existing check
  worker/dispatcher and PR dispatcher. Unsigned check history still returns 401;
  startup and idle observation report no warnings/errors.
  Provider-only ref observation, stale-operation resolution, native enforcement,
  final merge, real GitHub/OIDC acceptance and the remaining full specification
  stay open.

- Periodic provider ref synchronization: migration 039 adds server-owned
  repository connection versions, a frozen owner/attempt poll journal and
  immutable changed-ref observations. The background observer reads through the
  bound provider outside transactions, compares two head/main samples, and applies
  only under the same live lease, proposal version and repository configuration.
  Stable refs update recorded head/target without changing the merge base.
  Missing, moving and verified-but-unconfirmed changes clear review context while
  preserving last known SHAs; restoration cannot revive old approval. A timeout or
  throttle cannot erase a verified negative sample, while failures without drift
  only defer. Shared cooldown, content-operation UNKNOWN lanes, concurrent edits,
  connection edit/restore, expired workers and shutdown remain fenced. Ref updates,
  version/snapshot invalidation, system audit and an exact event commit together;
  SQL guards reject borrowed audit/event evidence and incomplete publication.
  The existing revocation dispatcher turns recorded drift into an exact-run check
  failure. The proposal-detail base-outdated flag now compares actual main with
  the recorded merge base even after target synchronization. Fifteen PostgreSQL
  scenarios and the HTTP proposal-detail regression cover these behaviors.
  The full workspace passes all 938 backend tests with the same two performance
  tests ignored. Workspace Clippy with warnings denied, formatting, runtime binary
  builds and exact OpenAPI comparison pass. Migration 039 is applied locally;
  its tables, connection-version column and deferred publication guard are
  verified, and a repeat migration run is clean.
  After extending long Retry-After coverage, all 15 ref-sync integration tests
  pass again with all features enabled. The development API was gracefully
  reloaded with its existing environment and is ready with one ref synchronizer
  alongside the existing check/PR tasks. Unsigned check history still returns
  401, and startup/idle observation reports no warnings/errors.
  Signed webhook ingestion, explicit refresh, full provider PR/comment sync,
  repository-wide external-main scanning without editable proposals, stale UNKNOWN
  resolution, native enforcement, final merge, real GitHub/OIDC acceptance and the
  remaining full specification stay open.

- Signed GitHub webhook intake: migration 040 adds immutable delivery receipts,
  current registered targets, an atomic repository wake counter and deferred
  audit/outbox completeness checks. HMAC-SHA256 verification authenticates original
  bytes before minimal JSON parsing; a reused delivery ID with a different body
  conflicts, while exact/concurrent retries share one receipt and wake without
  consuming new quota. Unsupported events, ping probes and unregistered bindings
  create no work. Payload SHAs, actors and PR state never modify site state.
  Wake generations survive in-flight ref reads and coalesce into follow-up work;
  existing live leases, UNKNOWN content mutations and provider cooldowns remain
  fenced. The HTTP route has a 25MiB actual-byte limit, two shared validation
  slots, blocking-pool hashing/parsing, an eight-second deadline and persistent
  per-repository admission quota. Missing secret configuration fails closed with
  503; secret values/references, signatures and raw bodies are not logged/stored.
  OpenAPI and the generated TypeScript contract include the signature-authenticated
  provider route. Four verifier, three HTTP-boundary, seven PostgreSQL-intake and
  three poller-wake scenarios cover authentication, size, capacity, scope, duplicate
  races, quota, audit rollback and lost-wake/cooldown behavior. All 955 backend
  tests pass with the same two performance tests ignored. The four verifier tests
  pass again after the equivalent hexadecimal-parser lint cleanup. All 811 frontend
  tests and the production build pass. Workspace Clippy with warnings denied,
  formatting, runtime binary builds and exact OpenAPI comparison pass. Migration
  040 is applied locally; both wake columns and the publication triggers are
  verified, and a repeat migration run is clean. The development API was gracefully
  reloaded with its existing environment and reports ready with the expected
  workers. Unsigned check history returns 401; webhook intake returns structured
  503 while the real secret remains unconfigured. Startup and idle observation
  report no warnings/errors. Real GitHub webhook
  registration/secret setup, explicit refresh, delivery operations/retention, full
  PR/comment and installation lifecycle synchronization, native enforcement, merge
  recovery and the remaining full specification stay open.

- Explicit proposal ref refresh: migration 041 journals immutable actor/key
  receipts bound to the proposal, organization and repository connection version.
  Admission rechecks current read access, permits organization readers, and commits
  the receipt with its human audit and exact outbox event. Replay remains free
  after quotas or a terminal transition and cannot move to another proposal.
  New requests are limited per actor across organizations, per proposal across
  actors, and per organization. The existing system observer consumes captured
  request generations without replacing live leases, bypassing provider cooldowns
  or resolving UNKNOWN content mutations. Requests during provider IO survive
  completion; an observation watermark preserves completed receipt status during
  later attempts. Expired leases report queued until reclaimed. Status rechecks
  the initiating actor's current access and exposes no provider diagnostics or
  raw source. Authenticated POST/status routes require the captured actor; writes
  also require CSRF and reject payload refs/query parameters. The proposal page
  offers explicit Git refresh, distinguishes acceptance from observation, retains
  one key through uncertain responses, polls accepted receipts without reposting,
  and reloads metadata after observation. Account/proposal changes cancel the old
  work; denied status reads purge proposal metadata. Outbox guards also preserve
  exact ref-observation, webhook and refresh event evidence while allowing one-way
  delivery bookkeeping. Ten PostgreSQL observer/
  admission cases, three HTTP integration cases and nine frontend state/page cases
  cover these behaviors. All 820 frontend tests and the production build pass.
  The focused frontend cases pass again after the disabled-button visual and
  completion-copy cleanup. An earlier backend run spanned host clamshell sleep,
  expiring existing lease and quota windows; all twelve affected cases pass
  unchanged in the awake rerun. Production fences and test deadlines are retained.
  The clean full workspace run passes all 968 backend tests, with the same two
  performance tests ignored.
  Workspace Clippy with warnings denied, formatting, final runtime binary builds
  and exact OpenAPI comparison pass. Migration 041 is applied locally; its recorded
  checksum matches the source, all five publication/evidence guards and both poll
  watermarks are verified, and a repeat run is clean. The development API was
  gracefully reloaded with its existing environment and reports ready with the
  expected workers. Both unsigned refresh routes and check history return 401;
  webhook intake remains unconfigured and returns structured 503. Startup and
  idle observation report no warnings/errors.
  Provider PR/comment and installation lifecycle synchronization, external-main
  scanning without editable proposals, stale UNKNOWN recovery, native enforcement,
  final merge, real GitHub/OIDC acceptance, physical UI acceptance and the remaining
  full specification stay open.

- Read-only PR lifecycle provider capability: added a title/body-free, non-debug,
  non-serialized lifecycle model and separate read-only provider/factory traits.
  GitHub reads one exact PR, shares the existing identity/scope validation, and
  requires consistent closure/merge metadata. A test merge commit on an open or
  closed-but-unmerged PR is not returned as a completed merge. Missing, malformed
  or contradictory merge metadata fails closed; provider throttles and absence
  preserve their typed outcomes. The PostgreSQL source resolves this capability
  through the existing verified frozen-binding cache, with binding failures
  checked before credentials. Three new transport scenarios cover lifecycle
  transitions, metadata privacy, malformed evidence, scope, errors and zero writes.
  All 43 Git adapter tests and all three connection factory tests pass, including
  the PostgreSQL rebinding scenario. All 160 application unit tests, workspace
  Clippy with warnings denied, formatting, runtime binary builds and exact OpenAPI
  comparison pass. This is the transport
  foundation: periodic/
  webhook-driven lifecycle observation, durable publication, external close/merge
  proposal transitions and independent merge reachability verification remain
  unfinished, together with the remaining full specification.

- Durable PR lifecycle observation: migration 042 adds per-proposal owner/attempt
  leases and immutable scope-bound evidence. A runtime observer samples an exact
  registered PR twice, checks reported merge-commit ancestry against stable main
  samples, and records OPEN/CLOSED/MERGED/MERGE_UNCONFIRMED/MISSING plus draft state.
  It never interprets provider facts as site approval or release. Context, binding
  and connection versions are rechecked before atomic observation/audit/outbox
  publication; stale/expired workers cannot publish. Fingerprints include the
  captured scope, so unchanged facts coalesce while new context gets fresh proof.
  Proposal changes, signed wakes and manual hints make idle polls due; events
  during IO survive completion. Shared cooldowns, a forty-second observation
  deadline, shutdown cancellation and reclaim preserve existing safety fences.
  Thirteen PostgreSQL scenarios cover these cases, main reachability for squash
  merges, malformed/borrowed publication evidence, metadata privacy, rollback,
  identity mismatch and unchanged proposal workflow, including continued observation
  after CLOSED/MERGED state changes. All 984 backend tests pass, with the same two
  performance tests ignored. Workspace Clippy with warnings denied,
  formatting, runtime binary builds and exact OpenAPI comparison pass. Migration
  042 is applied locally; its recorded checksum matches source, observation guards,
  wake watermarks and extended event guard are verified, and a repeat migration
  run is clean. The development API was gracefully reloaded with its existing
  environment and is ready with one lifecycle observer and the expected existing
  workers. Unsigned refresh/check history remains 401; webhook intake remains
  unconfigured with structured 503. Startup/idle observation has no warnings/errors.
  No real PR binding or provider pilot is configured in the local database.
  Proposal state transitions,
  external-merge provenance display, current-policy integration, UNKNOWN recovery,
  native enforcement, final merge and the remaining full specification stay open.

- Provider workflow projection: migration 043 adds an immutable system transition
  journal, a persistent review block and the proposal's last historical provider
  transition pointer. A separate runtime dispatcher admits only the latest fresh
  observation for the current proposal/connection/PR binding. Stable external
  closure closes an active proposal; independently verified merge reachability
  marks an active or CLOSED proposal MERGED. Missing/unconfirmed merge facts block
  review, detach the snapshot and demote APPROVED without otherwise closing the
  proposal. Recovery clears the block but never reopens CLOSED or revives a prior
  snapshot. Content operations in PENDING/RUNNING/UNKNOWN and MERGING proposals
  retain their existing journals and reconciliation path. Base and delivery status
  stay unchanged. Exact proposal frames, system audit and provenance outbox event
  commit atomically under database guards; history and event payloads are immutable.
  Concurrent candidate selection is rechecked in a new statement under the proposal
  lock: a deterministic PostgreSQL interleaving reproduced an already-applied
  candidate returning unavailable before the fix; the contender now returns idle.
  Workflow admission and completion also require consumed repository wakes and
  manual refresh generations. A regression reproduced an older close being
  applied after a newer hint; resampling is now required before workflow changes.
  Ten PostgreSQL workflow scenarios cover these regressions, rollback,
  concurrency, stale/rebound evidence, UNKNOWN preservation, explicit reopening
  boundaries and fresh snapshot identity after recovery. An authenticated HTTP
  scenario verifies bounded provenance, tenant scope and membership revocation.
  Proposal detail and the typed contract expose current blocking plus historical
  provider provenance; Hebrew UI distinguishes outside-site merge from site review
  and product release. Review preflight rejects recorded blocks, and superseded
  refresh receipts reload metadata. All 822 frontend tests and the production build
  pass. All 995 backend tests pass, with the same two performance tests ignored.
  Workspace Clippy with warnings denied, formatting, runtime binary builds and
  exact OpenAPI comparison pass. Migration 043 is applied locally; its SHA384
  checksum matches source, transition/proposal/event guards are verified, and a
  repeat migration run is clean. The development API was gracefully reloaded with
  its existing environment and is ready with one provider workflow dispatcher and
  the expected existing workers. Unsigned proposal/refresh/check reads remain 401;
  webhook intake remains unconfigured with structured 503. Startup/idle observation
  has no warnings/errors. There are no real PR bindings in the local database.
  Native provider enforcement, final site merge/reconciliation, explicit
  close/reopen operations, stale UNKNOWN resolution, provider comments and
  installation lifecycle, real GitHub/OIDC acceptance, physical UI acceptance and
  the remaining full specification stay open.

- Native GitHub enforcement evidence and Admin read: added a bounded, read-only adapter
  for repository squash settings, active effective branch rulesets (including
  inherited rules), and classic protection; omitted bypass actor visibility stays
  unknown, pagination is capped, and provider identity/configuration drift fails
  closed. Added non-serializable evidence models and a pure positive-witness
  assessment requiring independent ruleset enforcement for app-only updates,
  required PRs, the app-bound review check, strict up-to-date checks, and force
  push/deletion blocks. Classic protection contributes only when administrator
  enforcement is enabled and cannot prove app-only updates. The existing frozen
  GitHub binding factory now exposes this capability without adding permissions.
  An Admin-only, no-query HTTP read resolves the repository and check App from the
  server, requires the configured credential's numeric App ID to match, bounds
  concurrency and total observation time, compares two complete observations,
  then rechecks membership/user authority and repository configuration after all
  provider I/O. The response contains only scalar assessment and provenance, not
  raw provider settings. Four PostgreSQL API tests cover two-sample reads, strict
  request binding, denial before provider access, Admin revocation during IO, and
  shared cooldown after provider throttling; seven adapter tests, eight
  assessment tests, and three factory tests pass.
  Four GitHub App authentication tests and two OpenAPI contract tests pass. All
  824 frontend tests and the production build pass. Workspace Clippy with warnings
  denied, formatting, and a non-incremental API runtime binary build pass. The
  exported OpenAPI matches `docs/openapi.json` byte-for-byte, and the typed
  TypeScript client is regenerated from it. The Admin report UI separates
  repository squash configuration from branch-rule squash evidence. A parallel
  full workspace test run hit lease/timeout failures under load; rerunning the
  affected 393-test infrastructure integration suite serially passed all tests.
  Current main/check-result verification, site approval/readiness and merge
  authorization remain open, together with the full specification.

- GitHub squash-merge adapter foundation: added a separate provider mutation
  capability that reads the exact bound PR before writing, rejects closed,
  draft, wrong-head and wrong-repository requests, and sends the expected head
  SHA with an explicit `squash` method so GitHub can reject a race. It validates
  the returned merge SHA and success flag; uncertain transport/server outcomes
  remain unknown and are never retried. The 14 PR adapter tests pass and
  adapter-wide Clippy with warnings denied passes. This capability is not wired
  into a user workflow: durable operation admission, current main/check/native
  verification, authority checks and merge reconciliation still need to precede
  any product invocation.

- Server binding for squash merge: introduced a distinct application factory and
  resolved it through `PgGitHubSource`'s frozen repository/installation/main
  checks. API state now owns the factory behind server configuration so a later
  journal worker can use it; no HTTP route exposes this capability yet. Binding
  tests cover malformed and changed repository settings. Workspace Clippy with
  warnings denied and formatting pass.

- Exact-commit required-check evidence: the GitHub adapter now reads bounded
  Check Runs and combined commit statuses for one exact SHA, verifies provider
  identity and pagination stability, and discards provider URLs and descriptions.
  A pure application assessment requires every required context and exact App
  identity to succeed; missing results stay pending and non-success conclusions
  cannot pass. Three adapter scenarios and nine application native-enforcement
  tests pass. This is not yet tied to serialized merge admission or its final
  authorization/reconciliation checks.

- Merge policy gate: a pure application decision now requires Maintainer
  authority, an approved snapshot with current reviewer authority, no blocking
  threads or product questions, successful required checks on the reviewed
  target, no conflict, an open proposal-owned PR, and verified native
  protection. This is a policy contract only; the durable, fenced merge journal
  and provider reconciliation are still required before exposing mutation.
  The phase policy also makes any started attempt observation-only on retry;
  only an unstarted operation with all gates passing may cross the provider
  write boundary.

- Merge journal schema: migration 044 adds immutable captured merge scope, a
  repository-wide unresolved-operation lock, a lease-fenced write marker, and
  an append-only reconciliation result. Database guards require a current
  Maintainer, approved exact snapshot, fresh open PR observation, and atomic
  proposal transitions. A started write holds its repository lock until a
  terminal result; a pre-write failure invalidates approval and releases the
  lock. The migration applies in the PostgreSQL integration harness. The
  admission API, worker, provider recheck, and result publication code remain
  unimplemented, so no merge route is exposed.

- PR mergeability evidence: GitHub PR reads preserve its tri-state
  `mergeable` value and reject malformed provider data. A pending/null value
  remains unknown and cannot satisfy the conflict-free merge gate. Adapter
  tests cover true, false and malformed values; PR synchronization tests and
  workspace Clippy pass.

- Required-check provider seam: the read-only exact-commit observation
  capability now has its own frozen-binding factory, implemented by the GitHub
  source and exposed to server workflows. It remains distinct from the site's
  check publication capability. Workspace Clippy passes; merge admission does
  not consume this seam yet.

- Proposal base refresh: a Maintainer-only, expected-head endpoint records an
  idempotent operation, durable job, immutable intent/write/result evidence,
  audit and outbox event before a worker performs a no-rebase merge of current
  main into the proposal branch. A started write is observation-only on retry;
  only an exact operation/actor receipt can reconcile the new head. Successful
  refresh updates the proposal base/head/target and invalidates the active
  review snapshot. The UI polls the scoped job and displays the recorded result.
  GitHub conflict handling computes a bounded list of conflicting file paths
  and base/ours/theirs blob IDs. An authenticated, membership-scoped API loads
  each selected stage from its pinned commit; a scoped summary read restores the
  latest conflict after page reload, and the UI displays all three text versions.
  Historical stages remain readable after an edit and are labeled when refs move.
  The conflict panel opens the proposal book in a separate tab so its pinned
  evidence remains visible. The existing editor commits a user-selected
  resolution through its atomic expected-head save path, which validates the
  complete proposal book (including section IDs and references) before writing;
  a changed head invalidates the active review snapshot. Users can leave the
  editor without saving, return to the recorded stages later, and retry the
  base refresh after saving. Focused conflict UI tests cover the pinned content
  and separate-tab editor path.
  Local proposal API integration tests pass (16 scenarios); focused frontend
  tests pass (4 tests) and the production build succeeds. Conflict-stage unit
  coverage verifies disjoint edits, identical edits and overlapping edits.

- Durable squash merge: the server route admits only fresh approved snapshots
  after rereading Git refs, PR identity/state/mergeability, required checks and
  native squash protection. A repository-wide journal lock serializes target
  mutations; the worker rechecks authority and provider state before its
  write marker, then reconciles only an exact merged PR/commit reachable from
  main. `MERGE_WORKER_TIMEOUT_SECONDS` wires the worker into the server process.
  AC-12 now has a PostgreSQL worker-retry test: a recorded provider write is
  reclaimed, the existing merged PR/commit finalizes the result and schedules
  indexing, and the merge provider is never called again. This test exposed and
  fixed the lease snapshot alias, an update to a nonexistent repository version
  column, and lock release before the operation became terminal. Migration 068
  also restores snapshot activation and provider workflow state transitions
  through their exact same-transaction evidence rows. All 11 provider workflow
  tests pass. The full 394-test review integration binary is not green yet
  (351 passed, 43 failed); several remaining fixtures attempt proposal state
  changes without their lifecycle or merge journal records. Serialized
  competing merges remain open.

- Development repository administration: organization Admins can register a
  GitHub code repository from workspace settings by supplying its numeric
  repository ID, installation ID and canonical `owner/repository` name. The
  GitHub App verifies repository access and the provider's returned ID/name;
  the transaction rechecks active Admin authority, prevents collision with
  registered specification repositories, and writes an append-only audit
  event. The API contract and generated Angular types are updated. Frontend
  production build and all 836 frontend tests pass; API contract, Postgres
  authority, and GitHub metadata-token tests pass; workspace Clippy with
  warnings denied and formatting pass. Provider-backed registration has not
  yet been exercised against a live GitHub App installation.

- Inverse restoration planning: a pure application planner now compares a
  merged commit's parent tree, merged tree and current-main tree. It produces
  bounded restore/delete actions for Markdown, catalog and media paths, and
  refuses touched paths changed again on main, unmanaged paths, executable
  mode changes, duplicate tree entries, more than 50 files (the adapter's
  atomic-commit limit), more than 20 MiB total restoration data or an individual
  file above its 5 MiB read limit. It can materialize restore bytes from the
  pinned pre-merge commit through the provider's identity-checked blob reader.
  Four focused unit tests and application Clippy pass. History listing and
  preview are now connected, along with the durable inverse proposal endpoint,
  lease-fenced branch/commit worker and verified proposal finalization. AC-15
  restoration remains subject to live PostgreSQL migration and provider-backed
  recovery verification.

- Provider-pinned restoration preflight: the application can now resolve a
  candidate squash commit's one exact parent, confirm the squash is an ancestor
  of current main, and load parent/merge/main trees before invoking the bounded
  planner. Tree indexing also rejects case-insensitive path collisions. This
  is now called by an authorized read-only preview route and by the worker from
  the pinned main snapshot. The planner
  rereads main after tree comparison and rejects a preview if its SHA moved
  during provider reads. It now returns a stable SHA-256 fingerprint over the
  pinned commits and sorted inverse actions, suitable for durable submission
  and stale-plan rejection.

- Authorized merge history read: `GET /api/v1/history?repository_id=…`
  returns recent successful, journaled merges only when the caller is still an
  active organization member and the repository remains a registered GitHub
  repository on `main`. Each item carries the immutable merge SHA and the main
  SHA observed at resolution so restoration can bind to recorded evidence.
  The API is included in OpenAPI. An additional
  persistence lookup now resolves the source proposal, team, merge parent and
  repository binding for current proposal creators only. The history UI
  lets members choose a repository and merge, then inspect file actions and the
  current main SHA and open an inverse proposal from the exact preview. The
  request pins the fingerprint and main SHA, carries session/CSRF/actor and
  idempotency authority, and returns the durable job ticket. API/UI tests pass
  (838 frontend tests).

- Restoration write journal schema: a migration now reserves immutable source
  merge/parent/main SHAs and the plan fingerprint for each inverse proposal,
  plus append-only fenced phases for branch creation, branch readiness, commit
  start and verified commit. The result row requires the verified commit, DRAFT
  proposal head, operation result, audit event and outbox event to agree. The
  reservation API rechecks current membership and source merge evidence, writes
  an idempotent provisioning proposal, operation, job, audit, outbox and
  immutable intent. The worker is started with the service, reconciles provider
  results by operation trailer, verifies the exact resulting tree, and only
  then marks the proposal DRAFT. The live SQLx migration test validates the
  shared proposal-number sequence; a focused worker test enforces that only a
  BRANCH_READY phase can authorize the commit write. A reclaimed COMMIT_STARTED
  job only observes Git and defers if the operation receipt is not visible.
  Provider-backed branch/commit recovery and the full reservation journal still
  need dedicated PostgreSQL integration coverage.

- AI bundle export primitives: `application::ai_bundle` now defines a versioned
  server-owned manifest, validates stable identities, SHA formats, repository and
  archive paths, case-insensitive duplicates, and full-versus-restricted coverage.
  Versioned external-review instructions call out excluded context, evidence,
  human decisions, and untrusted source content without invoking a model. Two unit
  tests pass. Migrations 055–056 add an immutable-scope export reservation record,
  tenant/idempotency uniqueness, worker job binding, audit/outbox admission, and
  preparation lifecycle constraints. `POST /api/v1/proposals/{id}/exports` now
  creates an idempotent, head-pinned PREPARING ticket for full or selected-document
  scope. PostgreSQL integration covers reservation, replay, payload mismatch and
  stale-head rejection; the migration-backed suite and strict Clippy pass. Migration
  057 adds a lease-fenced preparation lifecycle and immutable job scope. The worker
  rechecks the proposal branch head, reads raw Markdown/catalog snapshots at the exact
  base/head commits, lists each pinned Git tree, rejects uncatalogued documents and invalid file modes,
  validates both complete catalogs and document identities, and rechecks actor, edit
  access, policy, and anchors around Git reads before emitting
  versioned instructions, a server-owned manifest, baseline/proposal catalogs,
  combined context and a bounded ZIP, then stores it through an explicit private
  S3-compatible adapter. Unchanged documents are represented once by a baseline alias;
  restricted scope records excluded IDs. Worker unit tests inspect actual ZIP entries;
  PostgreSQL tests cover claim, completion, stale-anchor rejection, replay and failure
  fencing. API status and download-link routes recheck active membership and proposal
  access; only READY, unexpired, still-current exports receive a 15-minute signed GET.
  Storage configuration is required for admission and the worker starts only when it
  is present. The object-store configuration and signed URL have not been exercised
  against a live S3-compatible service. At this export-only checkpoint proposal context
  and imports were still open; follow-up entries below describe the implemented work
  and remaining Stage 3 gaps.

- AI bundle import implementation: ZIP and folder uploads now stage a canonical
  result archive in private storage after bounded archive/path validation, identity
  checks against the server-owned manifest, and an initial three-way merge plan.
  Import sessions are durable, actor-scoped, expiring, and auditable. Preview pins
  the current proposal head and plan digest, displays disjoint merged edits and
  explicit conflict context, and exposes decisions/open questions as review-only
  suggestions. Apply rechecks branch ancestry, current proposal policy/access,
  preview digest, explicit delete confirmations, whole-book catalog/Markdown/link
  validity, and competing Git operations; it then performs one expected-head
  proposal-branch commit and verifies the operation receipt and resulting tree
  before updating the proposal, audit record, and outbox. A provider timeout now
  attempts a read-only receipt/tree reconciliation before reporting an unknown
  result. Expired staged objects are deleted by a service worker. Unsupported
  result schema errors report supported version 1.0. Validation failures return
  concise Hebrew repair guidance with the error category and corrective step;
  untrusted file contents are not echoed, and malformed JSON is not auto-repaired. A durable
  apply intent stores
  the expected proposal version and complete expected Git tree before the write;
  retries reconcile an exact provider operation receipt and tree before finalizing
  PostgreSQL, without repeating the write. If later commits advance the branch, recovery
  now searches bounded ancestry for the exact operation receipt, verifies its complete
  tree, rereads the branch tip and finalizes PostgreSQL to that current descendant head.
  Selected open-question suggestions are schema-checked against the proposal and
  export SHA, stored in the immutable apply intent, and recorded as IMPORTED
  product questions in the same database finalization transaction as the verified
  content commit. Suggested answers enter PROPOSED with no decider; a separate
  Product-qualified action is required to decide them. A PostgreSQL integration test
  verifies provenance, pending state, and duplicate-safe replay. Changed entries in
  decisions.md are matched to existing question IDs; unchanged answers are skipped,
  and changed answers become pending imported suggestions. End-to-end acceptance
  coverage remains open, so Stage 3 is incomplete. When an upload replays a result
  already applied, the newly uploaded private object is deleted instead of being
  orphaned outside the durable import-session cleanup index.

- AI bundle retention: the service cleanup worker now deletes expired export ZIPs
  after their seven-day retention and staged import results after 24 hours. Export
  expiry transitions the durable bundle to EXPIRED only after object deletion, clears
  the private storage key, and writes audit/outbox evidence while retaining the
  manifest, source hashes and proposal-context snapshot. An authorized editor can queue
  a new bundle from that exact snapshot after branch or base advancement, provided the
  proposal remains open, its branch identity and organization policy stay the same, and
  provider history still serves the pinned commits. The new archive has a fresh seven-day
  retention and its own audit trail.

- Proposal context in AI bundles: exports now include a snapshot of proposal title,
  description, UI impact, up to 500 latest product questions, decided product answers,
  and unresolved/imported suggestions. Context files are SHA-256 listed in the
  server-owned manifest and included in combined context. The repository has no
  separate organization product-rules registry, reference registry, or reusable
  output-template source; their bundle files say so explicitly and direct the reviewer
  to the included specification. Full AC-07/08/09/17 coverage remains open.

- AI bundle references and media: export scans the selected baseline and proposal
  Markdown for approved hyperlink destinations and local hashed raster images. It
  records link labels, paths, side, and destinations without fetching URLs. Referenced
  images are hash-checked, decoded under pixel/byte limits, re-encoded as metadata-free
  PNG previews, and paired with their source hash and alt text in an asset manifest.
  At most 100 images and 20 MiB of source or preview bytes are included. The ZIP
  manifest hashes the link and image files; file-count telemetry now counts actual
  ZIP entries. A read-only export preflight reports document/asset counts, source bytes,
  characters, rough tokens and suggested document groups before reservation; the
  proposal page can reserve, inspect and download a ready bundle. When preflight
  suggests multiple groups, it now downloads a shared coverage index with proposal/head
  identity and explicit document boundaries, and can start a related-scope preview
  for each group. Versioned export instructions tell reviewers to use an attached
  index, report only assigned document coverage, and avoid claiming full-book review
  from a single group. These remain separate exports rather than a durable linked split
  set; focused tests pass and end-to-end Stage 3 acceptance remains open.

- Export version pinning: new and renewed export records now use the same schema and
  instruction version constants as the generated archive. A forward migration permits
  existing immutable 1.0/1.3 records and new 1.4 instruction records. A PostgreSQL
  integration test verifies both initial reservation and snapshot renewal carry the
  current versions.
- Import staging now checks the bundle's organization policy version and proposal
  branch before accepting an upload, in addition to its READY/retention and actor
  checks. A PostgreSQL integration test changes policy after staging and verifies
  the stale bundle cannot start another import session.
- AI result ZIP decoder tests now exercise case-insensitive duplicate entries,
  actual symlink entries, high compression ratios and excessive entry counts, in
  addition to traversal and unsupported-file rejection. All four focused decoder
  tests pass; provider-level and complete AC-17 acceptance remain open.
- AI import result validation now requires reviewed and unreviewed document IDs to
  partition every document in the server-owned export manifest exactly once. A
  focused application test verifies an omitted document is rejected.
  Version 1.4 external-review instructions state this requirement; a forward database
  migration keeps earlier immutable instruction records valid.
- AI result three-way merge now preserves a final-newline change on either side
  when the other side edits different lines. Focused tests cover both edit orders;
  overlapping content edits remain explicit conflicts.
- AI import apply now retains existing catalog reading order, keeps renamed
  documents in place, omits deleted documents and appends selected new documents.
  The import preview explains this ordering rule, and a focused API unit test
  verifies the resulting order. A typed `reorder_catalog` result action can now
  set a complete validated book order and is selectable in preview/apply. External
  review instructions are version 1.5 and document the action; the database
  migration accepts existing immutable versions. Focused application/API tests
  cover complete-order validation and partial-apply consistency. Full import
  end-to-end acceptance remains open.

- AI import question and decision suggestions: schema 1.0 open-question files are
  checked for proposal/export identity, bounded text, supported pending states and
  duplicate IDs. Decision Markdown is parsed by stable question UUID and explicit
  blocking/decision fields; entries must resolve to an existing product question.
  Users select which items to import. The selection is pinned with the immutable apply
  intent and recovered with the exact Git operation after uncertain provider results.
  Finalization records each selected item with its import-session and source-item
  provenance. A repeated finalization for the same item is idempotent; altered content
  under that identity is rejected. Suggestions display as readable pending product
  review items and answers remain PROPOSED until a Product-qualified decision action.
  Focused application and PostgreSQL integration tests pass; the Angular production
  build passes. Human review of imported suggestions and end-to-end acceptance remain open.

- Provider conversation transport foundation (AC-14, GIT-07; partial): a separate
  GitHub App capability reads bounded issue comments for a repository- and
  branch-verified PR and validates provider IDs, author, body size and timestamps.
  Site comment writes carry an outbox operation marker; retries scan the bounded
  comment history and return the existing provider comment instead of posting it
  again. Marker injection in caller content is rejected. Transport tests cover
  paging and duplicate-safe replay; all 62 Git adapter tests and strict adapter
  Clippy pass. Durable synchronization with the site discussion outbox and
  provider reply ingestion are implemented in separate worker stages below.

- Durable outbound discussion delivery (AC-14, GIT-07; partial): migration 069
  adds a separate lease-fenced dispatch journal for site-authored OPEN/REPLY
  revisions. The worker resolves the exact repository, installation, branch and
  linked PR from server records, writes through the dedicated conversation
  capability, and records the provider comment identity plus a delivery audit.
  Provider calls happen outside transactions; a lost response is safe to retry
  because the provider adapter reconciles the outbox marker. Lifecycle/review
  state is untouched. The migration-backed discussion integration case passes,
  the workspace check passes, and strict Clippy passes for application,
  infrastructure and API crates. Migration 071 records a sanitized delivery
  error code. Internal comment history now includes dispatch state and attempt
  count; only the author or a maintainer can request an audited retry for a
  failed delivery. The explicit retry keeps the original outbox marker, so
  uncertain provider writes remain idempotent. A PostgreSQL test exercises
  failure, visible retry permission, audited requeue and one provider comment;
  the Angular discussion tests and production build pass. Edit synchronization
  and broader worker lease/recovery acceptance remain open.

- Provider conversation ingestion (GIT-07; partial): migration 070 adds a
  separately leased poll schedule and provider-comment inbox keyed by provider
  identity. The worker pages linked PR comments with a fixed page bound,
  excludes comments carrying the site outbox marker, persists edits by provider
  update time, and retries failed reads with bounded backoff. A proposal-scoped
  read endpoint applies existing discussion authorization and labels records as
  GitHub-originated. The Angular discussion view displays them as read-only with
  author and source attribution. A status endpoint and the UI show attempt count,
  last successful sync, and automatic retry state. The migration-backed test
  verifies duplicate polling, marker filtering, and that provider replies create
  neither internal discussion revisions nor official reviews. The targeted API
  check, frontend discussion tests, and production build pass. Broader worker
  failure/lease tests and outbound delivery retry visibility remain open.

- Official review state guard (AC-05): migration 072 permits proposal state
  changes to `CHANGES_REQUESTED` only when the current READY review snapshot has
  an effective request in the same transaction. It returns the proposal to
  `IN_REVIEW` only when that transaction replaces the final still-effective
  request, while preserving the original lifecycle, provider, submission,
  base-update, and merge transition guards. Comparison fixtures now close
  proposals through the authorized lifecycle endpoint instead of bypassing
  database invariants. The PostgreSQL comparison suite passes 104/104, including
  sequential replacement of independent Product and Development requests.
