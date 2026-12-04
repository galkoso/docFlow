-- Updating a proposal branch with the observed main ref is a durable provider
-- mutation. The intent, write boundary and reconciliation result are separate
-- immutable records so retries observe the first commit instead of merging twice.
CREATE UNIQUE INDEX proposal_base_update_job
  ON jobs(operation_id) WHERE kind='UPDATE_PROPOSAL_BASE';
CREATE INDEX proposal_base_update_claim
  ON jobs(available_at,created_at,id)
  WHERE kind='UPDATE_PROPOSAL_BASE' AND state IN ('QUEUED','RUNNING');

CREATE TABLE proposal_base_update_intents (
  operation_id uuid PRIMARY KEY,
  job_id uuid NOT NULL UNIQUE REFERENCES jobs(id),
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  repository_id uuid NOT NULL,
  actor_id uuid NOT NULL REFERENCES users(id),
  branch text NOT NULL CHECK(branch LIKE 'change/%' AND length(branch) BETWEEN 8 AND 100),
  remote_id text NOT NULL CHECK(remote_id~'^[1-9][0-9]{0,19}$'),
  installation_id text NOT NULL CHECK(installation_id~'^[1-9][0-9]{0,19}$'),
  expected_head text NOT NULL CHECK(expected_head~'^[a-f0-9]{40,128}$' AND length(expected_head)%2=0),
  expected_target text NOT NULL CHECK(expected_target~'^[a-f0-9]{40,128}$' AND length(expected_target)%2=0),
  proposal_version bigint NOT NULL CHECK(proposal_version>0),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  FOREIGN KEY(organization_id,operation_id) REFERENCES git_operations(organization_id,id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
CREATE INDEX proposal_base_update_history
  ON proposal_base_update_intents(organization_id,proposal_id,created_at DESC,operation_id);

CREATE TABLE proposal_base_update_writes (
  operation_id uuid PRIMARY KEY REFERENCES proposal_base_update_intents(operation_id),
  expected_head text NOT NULL CHECK(expected_head~'^[a-f0-9]{40,128}$' AND length(expected_head)%2=0),
  expected_target text NOT NULL CHECK(expected_target~'^[a-f0-9]{40,128}$' AND length(expected_target)%2=0),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current()
);

CREATE TABLE proposal_base_update_results (
  operation_id uuid PRIMARY KEY REFERENCES proposal_base_update_intents(operation_id),
  disposition text NOT NULL CHECK(disposition IN ('UPDATED','CONFLICT','SUPERSEDED','NOT_UPDATED')),
  new_head_sha text CHECK(new_head_sha~'^[a-f0-9]{40,128}$' AND length(new_head_sha)%2=0),
  observed_main_sha text CHECK(observed_main_sha~'^[a-f0-9]{40,128}$' AND length(observed_main_sha)%2=0),
  conflict_manifest jsonb CHECK(conflict_manifest IS NULL OR (jsonb_typeof(conflict_manifest)='object' AND octet_length(conflict_manifest::text)<=1048576)),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  fence_worker uuid NOT NULL,
  fence_attempt integer NOT NULL CHECK(fence_attempt>0),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  CHECK((disposition='UPDATED' AND new_head_sha IS NOT NULL AND observed_main_sha IS NOT NULL AND conflict_manifest IS NULL)
     OR (disposition='CONFLICT' AND new_head_sha IS NULL AND conflict_manifest IS NOT NULL)
     OR (disposition IN ('SUPERSEDED','NOT_UPDATED') AND new_head_sha IS NULL AND conflict_manifest IS NULL))
);

CREATE FUNCTION proposal_base_update_intent_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM git_operations o
      JOIN jobs j ON j.id=NEW.job_id AND j.organization_id=NEW.organization_id
      JOIN proposals p ON p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
      JOIN repositories r ON r.id=NEW.repository_id AND r.organization_id=NEW.organization_id
      JOIN memberships m ON m.organization_id=NEW.organization_id AND m.user_id=NEW.actor_id
      JOIN users u ON u.id=m.user_id
    WHERE o.id=NEW.operation_id AND o.organization_id=NEW.organization_id
      AND o.proposal_id=NEW.proposal_id AND o.actor_id=NEW.actor_id
      AND o.kind='REFRESH_BASE' AND o.state='PENDING' AND o.expected_sha=NEW.expected_head
      AND o.request_hash=NEW.request_hash
      AND j.operation_id=o.id AND j.kind='UPDATE_PROPOSAL_BASE' AND j.state='QUEUED' AND j.attempts=0
      AND j.payload=jsonb_build_object('operation_id',o.id)
      AND p.repository_id=NEW.repository_id AND p.branch=NEW.branch AND p.head_sha=NEW.expected_head
      AND p.target_sha=NEW.expected_target AND p.version=NEW.proposal_version
      AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
      AND r.provider='GITHUB' AND r.default_branch='main' AND r.remote_id=NEW.remote_id
      AND r.installation_id=NEW.installation_id
      AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE'
    FOR SHARE OF o,j,p,r,m,u
  ) THEN RAISE EXCEPTION 'base update intent requires current maintainer authority and proposal refs'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER proposal_base_update_intent_insert
  BEFORE INSERT ON proposal_base_update_intents
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_intent_guard();

CREATE FUNCTION proposal_base_update_write_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM proposal_base_update_intents i
      JOIN jobs j ON j.id=i.job_id JOIN git_operations o ON o.id=i.operation_id
      JOIN proposals p ON p.id=i.proposal_id JOIN repositories r ON r.id=i.repository_id
      JOIN memberships m ON m.organization_id=i.organization_id AND m.user_id=i.actor_id
      JOIN users u ON u.id=m.user_id
    WHERE i.operation_id=NEW.operation_id AND NEW.expected_head=i.expected_head
      AND NEW.expected_target=i.expected_target
      AND j.kind='UPDATE_PROPOSAL_BASE' AND j.state='RUNNING'
      AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
      AND j.leased_until>clock_timestamp() AND o.kind='REFRESH_BASE' AND o.state='PENDING'
      AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
      AND p.head_sha=i.expected_head AND p.target_sha=i.expected_target AND p.version=i.proposal_version
      AND m.role IN ('MAINTAINER','ADMIN') AND u.status='ACTIVE'
    FOR SHARE OF i,j,o,p,r,m,u
  ) THEN RAISE EXCEPTION 'base update write requires current proposal authority and live worker fence'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER proposal_base_update_write_insert
  BEFORE INSERT ON proposal_base_update_writes
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_write_guard();

CREATE FUNCTION proposal_base_update_result_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM proposal_base_update_intents i
      JOIN proposal_base_update_writes w ON w.operation_id=i.operation_id
      JOIN jobs j ON j.id=i.job_id JOIN git_operations o ON o.id=i.operation_id
    WHERE i.operation_id=NEW.operation_id AND i.request_hash=NEW.request_hash
      AND j.kind='UPDATE_PROPOSAL_BASE' AND j.state='RUNNING'
      AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
      AND j.leased_until>clock_timestamp() AND o.kind='REFRESH_BASE'
      AND o.state IN ('RUNNING','UNKNOWN')
    FOR SHARE OF i,w,j,o
  ) THEN RAISE EXCEPTION 'base update result requires its started write and live worker fence'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER proposal_base_update_result_insert
  BEFORE INSERT ON proposal_base_update_results
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_result_guard();

CREATE FUNCTION proposal_base_update_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'base update evidence is immutable'; END $$;
CREATE TRIGGER proposal_base_update_intent_immutable BEFORE UPDATE OR DELETE ON proposal_base_update_intents
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_immutable();
CREATE TRIGGER proposal_base_update_write_immutable BEFORE UPDATE OR DELETE ON proposal_base_update_writes
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_immutable();
CREATE TRIGGER proposal_base_update_result_immutable BEFORE UPDATE OR DELETE ON proposal_base_update_results
  FOR EACH ROW EXECUTE FUNCTION proposal_base_update_immutable();
