-- A merge is a separate, repository-serialized mutation lane. The persistent
-- repository lock survives worker/process loss and is released only with a
-- durable terminal reconciliation result.
CREATE UNIQUE INDEX merge_job ON jobs(operation_id) WHERE kind='MERGE_PROPOSAL';
CREATE INDEX merge_claim ON jobs(available_at,created_at,id)
  WHERE kind='MERGE_PROPOSAL' AND state IN ('QUEUED','RUNNING');

CREATE TABLE merge_intents (
  operation_id uuid PRIMARY KEY,
  job_id uuid NOT NULL UNIQUE REFERENCES jobs(id),
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  repository_id uuid NOT NULL,
  actor_id uuid NOT NULL REFERENCES users(id),
  snapshot_id uuid NOT NULL,
  pr_number bigint NOT NULL CHECK(pr_number>0),
  provider_id text NOT NULL CHECK(provider_id~'^[1-9][0-9]{0,19}$'),
  branch text NOT NULL CHECK(branch LIKE 'change/%' AND length(branch) BETWEEN 8 AND 100),
  remote_id text NOT NULL CHECK(remote_id~'^[1-9][0-9]{0,19}$'),
  installation_id text NOT NULL CHECK(installation_id~'^[1-9][0-9]{0,19}$'),
  expected_head text NOT NULL CHECK(expected_head~'^[a-f0-9]{40,128}$' AND length(expected_head)%2=0),
  expected_target text NOT NULL CHECK(expected_target~'^[a-f0-9]{40,128}$' AND length(expected_target)%2=0),
  merge_base_sha text NOT NULL CHECK(merge_base_sha~'^[a-f0-9]{40,128}$' AND length(merge_base_sha)%2=0),
  proposal_version bigint NOT NULL CHECK(proposal_version>0),
  configuration_version bigint NOT NULL CHECK(configuration_version>0),
  policy_version bigint NOT NULL CHECK(policy_version>0),
  fingerprint text NOT NULL CHECK(fingerprint~'^[a-f0-9]{64}$'),
  evidence_digest text NOT NULL CHECK(evidence_digest~'^[a-f0-9]{64}$'),
  authority_digest text NOT NULL CHECK(authority_digest~'^[a-f0-9]{64}$'),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  FOREIGN KEY(organization_id,operation_id) REFERENCES git_operations(organization_id,id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id),
  FOREIGN KEY(organization_id,proposal_id,snapshot_id) REFERENCES review_snapshots(organization_id,proposal_id,id)
);
CREATE INDEX merge_history ON merge_intents(organization_id,repository_id,created_at DESC,operation_id);

CREATE TABLE merge_repository_locks (
  repository_id uuid PRIMARY KEY,
  organization_id uuid NOT NULL,
  operation_id uuid NOT NULL UNIQUE,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id),
  FOREIGN KEY(organization_id,operation_id) REFERENCES git_operations(organization_id,id),
  FOREIGN KEY(operation_id) REFERENCES merge_intents(operation_id)
);

CREATE TABLE merge_writes (
  operation_id uuid PRIMARY KEY REFERENCES merge_intents(operation_id),
  expected_head text NOT NULL CHECK(expected_head~'^[a-f0-9]{40,128}$' AND length(expected_head)%2=0),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current()
);

CREATE TABLE merge_results (
  operation_id uuid PRIMARY KEY REFERENCES merge_intents(operation_id),
  disposition text NOT NULL CHECK(disposition IN ('MERGED','SUPERSEDED','NOT_MERGED','CONFLICT')),
  merge_commit_sha text CHECK(merge_commit_sha~'^[a-f0-9]{40,128}$' AND length(merge_commit_sha)%2=0),
  observed_main_sha text CHECK(observed_main_sha~'^[a-f0-9]{40,128}$' AND length(observed_main_sha)%2=0),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  CHECK((disposition='MERGED' AND merge_commit_sha IS NOT NULL AND observed_main_sha IS NOT NULL)
     OR (disposition<>'MERGED' AND merge_commit_sha IS NULL))
);

CREATE FUNCTION merge_intent_insert_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM git_operations o
    JOIN jobs j ON j.id=NEW.job_id AND j.organization_id=NEW.organization_id
    JOIN proposals p ON p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
    JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
    JOIN organizations g ON g.id=p.organization_id
    JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id
    JOIN review_snapshots s ON s.id=NEW.snapshot_id AND s.organization_id=p.organization_id AND s.proposal_id=p.id
    JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id
      AND b.repository_id=p.repository_id AND b.branch=p.branch
    JOIN proposal_pr_poll q ON q.proposal_id=p.id AND q.organization_id=p.organization_id AND q.repository_id=p.repository_id
    JOIN proposal_pr_observations v ON v.id=q.last_observation AND v.organization_id=p.organization_id
      AND v.proposal_id=p.id AND v.repository_id=p.repository_id
    WHERE o.id=NEW.operation_id AND o.organization_id=NEW.organization_id AND o.proposal_id=NEW.proposal_id
      AND o.actor_id=NEW.actor_id AND o.kind='MERGE' AND o.state='PENDING'
      AND o.request_hash=NEW.request_hash AND o.expected_sha=NEW.expected_head
      AND j.kind='MERGE_PROPOSAL' AND j.operation_id=o.id AND j.state='QUEUED' AND j.attempts=0
      AND j.payload=jsonb_build_object('operation_id',o.id)
      AND p.repository_id=NEW.repository_id AND p.state='APPROVED' AND p.active_review_snapshot_id=NEW.snapshot_id
      AND p.head_sha=NEW.expected_head AND p.target_sha=NEW.expected_target AND p.version=NEW.proposal_version
      AND p.review_configuration_version=NEW.configuration_version AND g.policy_version=NEW.policy_version
      AND p.branch=NEW.branch AND r.provider='GITHUB' AND r.default_branch='main'
      AND r.current_main_sha=NEW.expected_target AND ltrim(r.remote_id,'0+')=NEW.remote_id
      AND ltrim(r.installation_id,'0+')=NEW.installation_id
      AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE'
      AND s.state='READY' AND s.head_sha=NEW.expected_head AND s.target_sha=NEW.expected_target
      AND s.fingerprint=NEW.fingerprint AND s.configuration_version=NEW.configuration_version
      AND pr_sync_snapshot_current(NEW.organization_id,NEW.proposal_id,NEW.snapshot_id)
      AND b.pr_number=NEW.pr_number AND b.provider_id=NEW.provider_id
      AND q.worker IS NULL AND q.reason='OBSERVED' AND q.checked_at>clock_timestamp()-interval '90 seconds'
      AND q.scope=pr_lifecycle_scope(NEW.organization_id,NEW.proposal_id,NEW.repository_id)
      AND q.fingerprint=v.fingerprint AND v.scope=q.scope AND v.evidence->>'state'='OPEN'
      AND v.evidence->>'head_sha'=NEW.expected_head AND v.evidence->>'target_sha'=NEW.expected_target
      AND v.evidence->>'draft'='false'
    FOR SHARE OF o,j,p,r,g,m,u,s,b,q,v
  ) THEN RAISE EXCEPTION 'merge intent requires current approved proposal and exact open PR'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_intent_insert BEFORE INSERT ON merge_intents
  FOR EACH ROW EXECUTE FUNCTION merge_intent_insert_guard();

CREATE FUNCTION merge_repository_lock_insert_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM merge_intents i JOIN git_operations o ON o.id=i.operation_id
      WHERE i.operation_id=NEW.operation_id AND i.organization_id=NEW.organization_id
        AND i.repository_id=NEW.repository_id AND o.kind='MERGE' AND o.state IN ('PENDING','RUNNING','UNKNOWN'))
  THEN RAISE EXCEPTION 'repository merge lock requires an unresolved merge intent'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_repository_lock_insert BEFORE INSERT ON merge_repository_locks
  FOR EACH ROW EXECUTE FUNCTION merge_repository_lock_insert_guard();

CREATE FUNCTION merge_write_insert_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM merge_intents i JOIN jobs j ON j.id=i.job_id
      JOIN git_operations o ON o.id=i.operation_id JOIN proposals p ON p.id=i.proposal_id
      JOIN repositories r ON r.id=i.repository_id JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=i.actor_id
      JOIN users u ON u.id=m.user_id
      WHERE i.operation_id=NEW.operation_id AND NEW.expected_head=i.expected_head
        AND j.kind='MERGE_PROPOSAL' AND j.state='RUNNING' AND j.lease_owner=NEW.fence_worker
        AND j.attempts=NEW.fence_attempt AND j.leased_until>clock_timestamp()
        AND o.kind='MERGE' AND o.state='PENDING' AND o.request_hash=i.request_hash
        AND p.state='MERGING' AND p.active_review_snapshot_id=i.snapshot_id
        AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND p.version=i.proposal_version
        AND r.provider='GITHUB' AND r.default_branch='main' AND ltrim(r.remote_id,'0+')=i.remote_id
        AND ltrim(r.installation_id,'0+')=i.installation_id
        AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE'
      FOR SHARE OF i,j,o,p,r,m,u)
  THEN RAISE EXCEPTION 'merge write requires current authority and exact live job fence'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_write_insert BEFORE INSERT ON merge_writes
  FOR EACH ROW EXECUTE FUNCTION merge_write_insert_guard();

CREATE FUNCTION merge_result_insert_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM merge_intents i JOIN merge_writes w ON w.operation_id=i.operation_id
      JOIN jobs j ON j.id=i.job_id JOIN git_operations o ON o.id=i.operation_id
      WHERE i.operation_id=NEW.operation_id AND i.request_hash=NEW.request_hash
        AND j.kind='MERGE_PROPOSAL' AND j.state='RUNNING' AND j.lease_owner=NEW.fence_worker
        AND j.attempts=NEW.fence_attempt AND j.leased_until>clock_timestamp()
        AND o.kind='MERGE' AND o.state IN ('RUNNING','UNKNOWN')
      FOR SHARE OF i,w,j,o)
  THEN RAISE EXCEPTION 'merge result requires its started write and current lease'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_result_insert BEFORE INSERT ON merge_results
  FOR EACH ROW EXECUTE FUNCTION merge_result_insert_guard();

CREATE FUNCTION merge_journal_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'merge journal evidence is immutable'; END $$;
CREATE TRIGGER merge_intent_immutable BEFORE UPDATE OR DELETE ON merge_intents
  FOR EACH ROW EXECUTE FUNCTION merge_journal_immutable();
CREATE TRIGGER merge_intent_no_truncate BEFORE TRUNCATE ON merge_intents
  FOR EACH STATEMENT EXECUTE FUNCTION merge_journal_immutable();
CREATE TRIGGER merge_write_immutable BEFORE UPDATE OR DELETE ON merge_writes
  FOR EACH ROW EXECUTE FUNCTION merge_journal_immutable();
CREATE TRIGGER merge_write_no_truncate BEFORE TRUNCATE ON merge_writes
  FOR EACH STATEMENT EXECUTE FUNCTION merge_journal_immutable();
CREATE TRIGGER merge_result_immutable BEFORE UPDATE OR DELETE ON merge_results
  FOR EACH ROW EXECUTE FUNCTION merge_journal_immutable();
CREATE TRIGGER merge_result_no_truncate BEFORE TRUNCATE ON merge_results
  FOR EACH STATEMENT EXECUTE FUNCTION merge_journal_immutable();
CREATE FUNCTION merge_repository_lock_release() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='UPDATE' OR NOT EXISTS(SELECT 1 FROM git_operations o
      WHERE o.id=OLD.operation_id AND o.state IN ('SUCCEEDED','FAILED')
        AND (EXISTS(SELECT 1 FROM merge_results x WHERE x.operation_id=o.id)
          OR NOT EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id))) THEN
    RAISE EXCEPTION 'merge repository lock can only be released after terminal reconciliation';
  END IF;
  RETURN OLD;
END $$;
CREATE TRIGGER merge_repository_lock_release BEFORE UPDATE OR DELETE ON merge_repository_locks
  FOR EACH ROW EXECUTE FUNCTION merge_repository_lock_release();
CREATE TRIGGER merge_repository_lock_no_truncate BEFORE TRUNCATE ON merge_repository_locks
  FOR EACH STATEMENT EXECUTE FUNCTION merge_journal_immutable();

CREATE FUNCTION merge_scope_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_TABLE_NAME='jobs' AND OLD.kind='MERGE_PROPOSAL' THEN
    IF TG_OP='DELETE' OR ROW(NEW.id,NEW.organization_id,NEW.operation_id,NEW.kind,NEW.payload,NEW.max_attempts,NEW.created_at)
        IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.operation_id,OLD.kind,OLD.payload,OLD.max_attempts,OLD.created_at)
      OR (OLD.state IN ('SUCCEEDED','FAILED','CANCELLED') AND NEW.state<>OLD.state)
      OR (NEW.state='SUCCEEDED' AND NOT EXISTS(SELECT 1 FROM merge_results WHERE operation_id=OLD.operation_id AND disposition='MERGED'))
      OR (NEW.state='FAILED' AND EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=OLD.operation_id)
          AND NOT EXISTS(SELECT 1 FROM merge_results WHERE operation_id=OLD.operation_id)) THEN
      RAISE EXCEPTION 'merge job requires its dedicated journal';
    END IF;
  ELSIF TG_TABLE_NAME='git_operations' AND OLD.kind='MERGE' THEN
    IF TG_OP='DELETE' OR ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.actor_id,NEW.kind,NEW.idempotency_key,
        NEW.request_hash,NEW.expected_sha,NEW.created_at)
        IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.actor_id,OLD.kind,OLD.idempotency_key,
          OLD.request_hash,OLD.expected_sha,OLD.created_at)
      OR (OLD.state IN ('SUCCEEDED','FAILED') AND NEW.state<>OLD.state)
      OR (NEW.state='RUNNING' AND NOT EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=OLD.id))
      OR (NEW.state='PENDING' AND OLD.state<>'PENDING')
      OR (NEW.state='SUCCEEDED' AND NOT EXISTS(SELECT 1 FROM merge_results WHERE operation_id=OLD.id AND disposition='MERGED'))
      OR (NEW.state='FAILED' AND EXISTS(SELECT 1 FROM merge_writes WHERE operation_id=OLD.id)
          AND NOT EXISTS(SELECT 1 FROM merge_results WHERE operation_id=OLD.id)) THEN
      RAISE EXCEPTION 'merge operation requires its dedicated journal';
    END IF;
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_job_scope BEFORE UPDATE OR DELETE ON jobs
  FOR EACH ROW EXECUTE FUNCTION merge_scope_guard();
CREATE TRIGGER merge_operation_scope BEFORE UPDATE OR DELETE ON git_operations
  FOR EACH ROW EXECUTE FUNCTION merge_scope_guard();

CREATE FUNCTION merge_proposal_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op merge_intents%ROWTYPE; result merge_results%ROWTYPE;
BEGIN
  IF NEW.state=OLD.state THEN RETURN NEW; END IF;
  IF NEW.state='MERGING' AND OLD.state='APPROVED' THEN
    SELECT * INTO op FROM merge_intents WHERE proposal_id=OLD.id AND organization_id=OLD.organization_id
      AND snapshot_id=OLD.active_review_snapshot_id ORDER BY created_at DESC LIMIT 1;
    IF op.operation_id IS NULL OR op.created_transaction<>txid_current()
      OR NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=op.operation_id
        AND l.repository_id=OLD.repository_id AND l.organization_id=OLD.organization_id)
      OR ROW(NEW.version,NEW.head_sha,NEW.target_sha,NEW.active_review_snapshot_id)
        IS DISTINCT FROM ROW(OLD.version,OLD.head_sha,OLD.target_sha,OLD.active_review_snapshot_id) THEN
      RAISE EXCEPTION 'MERGING requires its atomic current merge reservation';
    END IF;
  ELSIF OLD.state='MERGING' AND NEW.state IN ('MERGED','APPROVED','IN_REVIEW') THEN
    SELECT * INTO op FROM merge_intents WHERE proposal_id=OLD.id AND organization_id=OLD.organization_id
      AND snapshot_id=OLD.active_review_snapshot_id ORDER BY created_at DESC LIMIT 1;
    SELECT * INTO result FROM merge_results WHERE operation_id=op.operation_id;
    IF op.operation_id IS NULL THEN
      RAISE EXCEPTION 'merge resolution requires its original intent';
    ELSIF result.operation_id IS NULL THEN
      IF NEW.state<>'IN_REVIEW' OR NEW.active_review_snapshot_id IS NOT NULL OR NEW.version<>OLD.version+1
        OR NOT EXISTS(SELECT 1 FROM git_operations o JOIN jobs j ON j.operation_id=o.id
          WHERE o.id=op.operation_id AND o.state='FAILED' AND j.state='FAILED'
            AND NOT EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id)
            AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=o.id)) THEN
        RAISE EXCEPTION 'pre-write merge failure must invalidate the prior approval';
      END IF;
    ELSIF result.created_transaction<>txid_current()
      OR (result.disposition='MERGED' AND (NEW.state<>'MERGED' OR NEW.target_sha<>result.observed_main_sha
        OR NEW.active_review_snapshot_id IS NOT NULL))
      OR (result.disposition<>'MERGED' AND (NEW.state='MERGED' OR NEW.active_review_snapshot_id IS NOT NULL)) THEN
      RAISE EXCEPTION 'merge resolution requires its atomic provider result';
    END IF;
  ELSE
    RAISE EXCEPTION 'proposal merge state transition is invalid';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_proposal_state BEFORE UPDATE OF state ON proposals
  FOR EACH ROW EXECUTE FUNCTION merge_proposal_guard();

CREATE FUNCTION merge_journal_complete() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op uuid; valid boolean;
BEGIN
  IF TG_TABLE_NAME='jobs' THEN
    IF NEW.kind<>'MERGE_PROPOSAL' THEN RETURN NULL; END IF; op:=NEW.operation_id;
  ELSIF TG_TABLE_NAME='git_operations' THEN
    IF NEW.kind<>'MERGE' THEN RETURN NULL; END IF; op:=NEW.id;
  ELSIF TG_TABLE_NAME='merge_intents' THEN op:=NEW.operation_id;
  ELSE op:=NEW.operation_id; END IF;
  SELECT EXISTS(
    SELECT 1 FROM merge_intents i JOIN jobs j ON j.id=i.job_id AND j.operation_id=i.operation_id
      JOIN git_operations o ON o.id=i.operation_id AND o.organization_id=i.organization_id
      JOIN outbox e ON e.id=i.event_id LEFT JOIN merge_writes w ON w.operation_id=i.operation_id
      JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id
      JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id
      LEFT JOIN merge_results x ON x.operation_id=i.operation_id
    WHERE i.operation_id=op AND i.organization_id=o.organization_id AND i.proposal_id=o.proposal_id
      AND i.actor_id=o.actor_id AND i.request_hash=o.request_hash AND i.expected_head=o.expected_sha
      AND j.kind='MERGE_PROPOSAL' AND j.organization_id=i.organization_id AND o.kind='MERGE'
      AND e.organization_id=i.organization_id AND e.entity_id=i.proposal_id AND e.event_type='MERGE_RESERVED'
      AND e.sent_at IS NOT NULL
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=i.audit_id AND a.organization_id=i.organization_id
        AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
        AND a.action='MERGE_RESERVED' AND a.after_ref=i.snapshot_id::text)
      AND ((x.operation_id IS NULL AND o.state IN ('PENDING','RUNNING','UNKNOWN','FAILED')
        AND j.state IN ('QUEUED','RUNNING','FAILED') AND (o.state<>'FAILED' OR j.state='FAILED')
        AND ((w.operation_id IS NULL AND o.state IN ('PENDING','FAILED'))
          OR (w.operation_id IS NOT NULL AND o.state IN ('RUNNING','UNKNOWN')))
        AND ((o.state IN ('PENDING','RUNNING','UNKNOWN') AND EXISTS(SELECT 1 FROM merge_repository_locks l
            WHERE l.operation_id=i.operation_id AND l.repository_id=i.repository_id))
          OR (o.state='FAILED' AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=i.operation_id)))
        AND ((o.state IN ('PENDING','RUNNING','UNKNOWN') AND p.state='MERGING'
            AND p.active_review_snapshot_id=i.snapshot_id)
          OR (o.state='FAILED' AND p.state='IN_REVIEW' AND p.active_review_snapshot_id IS NULL))
       OR (x.operation_id IS NOT NULL AND o.state=CASE WHEN x.disposition='MERGED' THEN 'SUCCEEDED' ELSE 'FAILED' END
        AND j.state=CASE WHEN x.disposition='MERGED' THEN 'SUCCEEDED' ELSE 'FAILED' END
        AND j.result=jsonb_build_object('phase',x.disposition,'merge_commit_sha',x.merge_commit_sha)
        AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=x.audit_id AND a.organization_id=i.organization_id
          AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
          AND a.action='MERGE_RESOLVED' AND a.result=x.disposition)
        AND EXISTS(SELECT 1 FROM outbox z WHERE z.id=x.event_id AND z.organization_id=i.organization_id
          AND z.event_type='MERGE_RESOLVED' AND z.entity_id=i.proposal_id
          AND z.payload=jsonb_build_object('operation_id',i.operation_id,'disposition',x.disposition,
            'merge_commit_sha',x.merge_commit_sha,'observed_main_sha',x.observed_main_sha))
        AND ((x.disposition='MERGED' AND p.state='MERGED' AND p.target_sha=x.observed_main_sha
            AND p.active_review_snapshot_id IS NULL AND r.current_main_sha=x.observed_main_sha)
          OR (x.disposition<>'MERGED' AND p.state='IN_REVIEW' AND p.active_review_snapshot_id IS NULL))
        AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=i.operation_id)))
      AND (w.operation_id IS NULL OR EXISTS(SELECT 1 FROM audit_events a WHERE a.organization_id=i.organization_id
        AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
        AND a.action='MERGE_WRITE_STARTED' AND a.after_ref=i.expected_head))
  )) INTO valid;
  IF NOT valid THEN RAISE EXCEPTION 'merge journal requires its exact durable reservation and reconciliation'; END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER merge_intent_complete AFTER INSERT ON merge_intents
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merge_journal_complete();
CREATE CONSTRAINT TRIGGER merge_job_complete AFTER INSERT OR UPDATE ON jobs
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merge_journal_complete();
CREATE CONSTRAINT TRIGGER merge_operation_complete AFTER INSERT OR UPDATE ON git_operations
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merge_journal_complete();
CREATE CONSTRAINT TRIGGER merge_write_complete AFTER INSERT ON merge_writes
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merge_journal_complete();
CREATE CONSTRAINT TRIGGER merge_result_complete AFTER INSERT ON merge_results
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION merge_journal_complete();

CREATE FUNCTION merge_event_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF EXISTS(SELECT 1 FROM merge_intents WHERE event_id=OLD.id)
    OR EXISTS(SELECT 1 FROM merge_results WHERE event_id=OLD.id) THEN
    IF TG_OP='DELETE' THEN RAISE EXCEPTION 'merge outbox event is durable'; END IF;
    IF ROW(NEW.id,NEW.organization_id,NEW.event_type,NEW.entity_id,NEW.payload,NEW.created_at)
       IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.event_type,OLD.entity_id,OLD.payload,OLD.created_at)
      OR (OLD.sent_at IS NOT NULL AND NEW.sent_at IS DISTINCT FROM OLD.sent_at) THEN
      RAISE EXCEPTION 'merge outbox scope is immutable';
    END IF;
  END IF;
  IF TG_OP='DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER merge_event_guard BEFORE UPDATE OR DELETE ON outbox
  FOR EACH ROW EXECUTE FUNCTION merge_event_guard();
