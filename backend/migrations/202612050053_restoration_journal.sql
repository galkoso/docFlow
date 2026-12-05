-- Inverse proposal creation is a two-write workflow (branch, then commit).
-- Preserve immutable source evidence and append-only write phases so recovery
-- can observe each completed side effect instead of replaying it blindly.
CREATE UNIQUE INDEX restoration_job ON jobs(operation_id)
  WHERE kind='RESTORE_PROPOSAL';
CREATE INDEX restoration_claim ON jobs(available_at,created_at,id)
  WHERE kind='RESTORE_PROPOSAL' AND state IN ('QUEUED','RUNNING');

CREATE TABLE proposal_restorations (
  operation_id uuid PRIMARY KEY,
  job_id uuid NOT NULL UNIQUE REFERENCES jobs(id),
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  repository_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  source_merge_operation_id uuid NOT NULL,
  source_merge_sha text NOT NULL CHECK(source_merge_sha~'^[a-f0-9]{40,128}$' AND length(source_merge_sha)%2=0),
  source_parent_sha text NOT NULL CHECK(source_parent_sha~'^[a-f0-9]{40,128}$' AND length(source_parent_sha)%2=0),
  expected_main_sha text NOT NULL CHECK(expected_main_sha~'^[a-f0-9]{40,128}$' AND length(expected_main_sha)%2=0),
  plan_fingerprint text NOT NULL CHECK(plan_fingerprint~'^[a-f0-9]{64}$'),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  idempotency_key text NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 200),
  branch text NOT NULL CHECK(branch LIKE 'change/%' AND length(branch) BETWEEN 8 AND 100),
  remote_id text NOT NULL CHECK(remote_id~'^[1-9][0-9]{0,19}$'),
  installation_id text NOT NULL CHECK(installation_id~'^[1-9][0-9]{0,19}$'),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  UNIQUE(organization_id,proposal_id),
  FOREIGN KEY(organization_id,operation_id) REFERENCES git_operations(organization_id,id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id),
  FOREIGN KEY(source_merge_operation_id) REFERENCES merge_results(operation_id),
  UNIQUE(organization_id,actor_id,idempotency_key)
);
CREATE INDEX restoration_merge_history ON proposal_restorations(repository_id,source_merge_sha,created_at DESC);

CREATE FUNCTION restoration_intent_admit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM git_operations o
    JOIN jobs j ON j.id=NEW.job_id AND j.operation_id=o.id AND j.organization_id=o.organization_id
    JOIN proposals p ON p.id=NEW.proposal_id AND p.organization_id=o.organization_id
    JOIN repositories r ON r.id=NEW.repository_id AND r.organization_id=o.organization_id
    JOIN merge_results x ON x.operation_id=NEW.source_merge_operation_id
      AND x.merge_commit_sha=NEW.source_merge_sha AND x.disposition='MERGED'
    JOIN merge_intents i ON i.operation_id=x.operation_id AND i.repository_id=NEW.repository_id
      AND i.organization_id=o.organization_id AND i.expected_target=NEW.source_parent_sha
    JOIN memberships m ON m.organization_id=NEW.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id
    WHERE o.id=NEW.operation_id AND o.proposal_id=NEW.proposal_id AND o.actor_id=NEW.actor_id
      AND o.kind='REVERT' AND o.state='PENDING' AND o.expected_sha=NEW.expected_main_sha
      AND o.request_hash=NEW.request_hash AND o.idempotency_key=NEW.idempotency_key
      AND j.kind='RESTORE_PROPOSAL' AND j.state='QUEUED' AND j.attempts=0
      AND j.payload=jsonb_build_object('operation_id',o.id)
      AND p.repository_id=NEW.repository_id AND p.branch=NEW.branch AND p.state='PROVISIONING'
      AND r.provider='GITHUB' AND r.default_branch='main'
      AND ltrim(r.remote_id,'0+')=NEW.remote_id AND ltrim(r.installation_id,'0+')=NEW.installation_id
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE'
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=NEW.audit_id AND a.organization_id=NEW.organization_id
        AND a.actor_id=NEW.actor_id AND a.entity_id=NEW.proposal_id AND a.operation_id=NEW.operation_id
        AND a.action='PROPOSAL_RESTORATION_RESERVED' AND a.result='PENDING')
      AND EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id
        AND e.entity_id=NEW.proposal_id AND e.event_type='PROPOSAL_RESTORATION_RESERVED')
    FOR SHARE OF o,j,p,r,m,u
  ) THEN RAISE EXCEPTION 'restoration intent requires authorized journaled merge and queued operation'; END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;
CREATE TRIGGER restoration_intent_admit BEFORE INSERT ON proposal_restorations
  FOR EACH ROW EXECUTE FUNCTION restoration_intent_admit();

CREATE FUNCTION restoration_intent_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'restoration intent is immutable'; END $$;
CREATE TRIGGER restoration_intent_immutable BEFORE UPDATE OR DELETE ON proposal_restorations
  FOR EACH ROW EXECUTE FUNCTION restoration_intent_immutable();
CREATE TRIGGER restoration_intent_no_truncate BEFORE TRUNCATE ON proposal_restorations
  FOR EACH STATEMENT EXECUTE FUNCTION restoration_intent_immutable();

-- Events are append-only; their uniqueness and predecessor checks enforce the
-- required branch-create -> commit order on every retry.
CREATE TABLE restoration_writes (
  operation_id uuid NOT NULL REFERENCES proposal_restorations(operation_id),
  phase text NOT NULL CHECK(phase IN ('BRANCH_STARTED','BRANCH_READY','COMMIT_STARTED','COMMIT_VERIFIED')),
  branch_sha text CHECK(branch_sha~'^[a-f0-9]{40,128}$' AND length(branch_sha)%2=0),
  commit_sha text CHECK(commit_sha~'^[a-f0-9]{40,128}$' AND length(commit_sha)%2=0),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  PRIMARY KEY(operation_id,phase),
  CHECK((phase IN ('BRANCH_READY','COMMIT_STARTED') AND branch_sha IS NOT NULL AND commit_sha IS NULL)
     OR (phase='COMMIT_VERIFIED' AND branch_sha IS NOT NULL AND commit_sha IS NOT NULL)
     OR (phase='BRANCH_STARTED' AND branch_sha IS NULL AND commit_sha IS NULL))
);
CREATE FUNCTION restoration_write_admit() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE intent proposal_restorations%ROWTYPE; prior text;
BEGIN
  SELECT * INTO intent FROM proposal_restorations WHERE operation_id=NEW.operation_id;
  IF intent.operation_id IS NULL OR NOT EXISTS(
    SELECT 1 FROM jobs j JOIN git_operations o ON o.id=j.operation_id AND o.organization_id=j.organization_id
    JOIN proposals p ON p.id=intent.proposal_id AND p.organization_id=intent.organization_id
    JOIN repositories r ON r.id=intent.repository_id AND r.organization_id=intent.organization_id
    JOIN memberships m ON m.organization_id=intent.organization_id AND m.user_id=intent.actor_id
    JOIN users u ON u.id=m.user_id
    WHERE j.id=intent.job_id AND j.organization_id=intent.organization_id AND j.kind='RESTORE_PROPOSAL'
      AND j.state='RUNNING' AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
      AND j.leased_until>clock_timestamp() AND o.id=NEW.operation_id AND o.kind='REVERT'
      AND o.state IN ('RUNNING','UNKNOWN') AND p.state='PROVISIONING' AND p.branch=intent.branch
      AND r.provider='GITHUB' AND r.default_branch='main'
      AND ltrim(r.remote_id,'0+')=intent.remote_id AND ltrim(r.installation_id,'0+')=intent.installation_id
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE'
  ) THEN RAISE EXCEPTION 'restoration write requires live authorized worker fence'; END IF;
  SELECT phase INTO prior FROM restoration_writes WHERE operation_id=NEW.operation_id
    ORDER BY CASE phase WHEN 'BRANCH_STARTED' THEN 1 WHEN 'BRANCH_READY' THEN 2 WHEN 'COMMIT_STARTED' THEN 3 WHEN 'COMMIT_VERIFIED' THEN 4 END DESC LIMIT 1;
  IF (NEW.phase='BRANCH_STARTED' AND prior IS NOT NULL)
    OR (NEW.phase='BRANCH_READY' AND prior IS DISTINCT FROM 'BRANCH_STARTED')
    OR (NEW.phase='COMMIT_STARTED' AND prior IS DISTINCT FROM 'BRANCH_READY')
    OR (NEW.phase='COMMIT_VERIFIED' AND prior IS DISTINCT FROM 'COMMIT_STARTED') THEN
    RAISE EXCEPTION 'restoration write phase is out of order';
  END IF;
  IF NEW.phase IN ('BRANCH_READY','COMMIT_STARTED','COMMIT_VERIFIED')
    AND NEW.branch_sha<>intent.expected_main_sha THEN
    RAISE EXCEPTION 'restoration branch must match pinned main';
  END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;
CREATE TRIGGER restoration_write_admit BEFORE INSERT ON restoration_writes
  FOR EACH ROW EXECUTE FUNCTION restoration_write_admit();
CREATE TRIGGER restoration_write_immutable BEFORE UPDATE OR DELETE ON restoration_writes
  FOR EACH ROW EXECUTE FUNCTION restoration_intent_immutable();
CREATE TRIGGER restoration_write_no_truncate BEFORE TRUNCATE ON restoration_writes
  FOR EACH STATEMENT EXECUTE FUNCTION restoration_intent_immutable();

CREATE TABLE restoration_results (
  operation_id uuid PRIMARY KEY REFERENCES proposal_restorations(operation_id),
  commit_sha text NOT NULL CHECK(commit_sha~'^[a-f0-9]{40,128}$' AND length(commit_sha)%2=0),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current()
);
CREATE FUNCTION restoration_result_admit() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE intent proposal_restorations%ROWTYPE;
BEGIN
  SELECT * INTO intent FROM proposal_restorations WHERE operation_id=NEW.operation_id;
  IF intent.operation_id IS NULL OR NEW.request_hash<>intent.request_hash
    OR NOT EXISTS(SELECT 1 FROM restoration_writes w WHERE w.operation_id=NEW.operation_id
      AND w.phase='COMMIT_VERIFIED' AND w.commit_sha=NEW.commit_sha)
    OR NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=intent.job_id AND j.state='RUNNING'
      AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt AND j.leased_until>clock_timestamp())
    OR NOT EXISTS(SELECT 1 FROM git_operations o WHERE o.id=NEW.operation_id
      AND o.organization_id=intent.organization_id AND o.kind='REVERT'
      AND o.state='SUCCEEDED' AND o.result_sha=NEW.commit_sha)
    OR NOT EXISTS(SELECT 1 FROM proposals p WHERE p.id=intent.proposal_id
      AND p.organization_id=intent.organization_id AND p.state='DRAFT'
      AND p.head_sha=NEW.commit_sha AND p.repository_id=intent.repository_id)
    OR NOT EXISTS(SELECT 1 FROM audit_events a WHERE a.id=NEW.audit_id AND a.organization_id=intent.organization_id
      AND a.actor_id=intent.actor_id AND a.entity_id=intent.proposal_id AND a.operation_id=NEW.operation_id
      AND a.action='PROPOSAL_RESTORATION_COMPLETED' AND a.result='VERIFIED')
    OR NOT EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=intent.organization_id
      AND e.entity_id=intent.proposal_id AND e.event_type='PROPOSAL_RESTORATION_COMPLETED') THEN
    RAISE EXCEPTION 'restoration result requires verified inverse commit and complete evidence';
  END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;
CREATE TRIGGER restoration_result_admit BEFORE INSERT ON restoration_results
  FOR EACH ROW EXECUTE FUNCTION restoration_result_admit();
CREATE TRIGGER restoration_result_immutable BEFORE UPDATE OR DELETE ON restoration_results
  FOR EACH ROW EXECUTE FUNCTION restoration_intent_immutable();
CREATE TRIGGER restoration_result_no_truncate BEFORE TRUNCATE ON restoration_results
  FOR EACH STATEMENT EXECUTE FUNCTION restoration_intent_immutable();
