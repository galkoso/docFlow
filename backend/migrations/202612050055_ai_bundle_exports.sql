-- Export reservations pin the proposal context before any provider or object
-- storage IO. The worker fills manifest/storage only after validating snapshots.
CREATE TABLE export_bundles (
  id uuid PRIMARY KEY,
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  idempotency_key text NOT NULL CHECK(length(idempotency_key) BETWEEN 1 AND 200),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  base_sha text NOT NULL CHECK(base_sha~'^[a-f0-9]{40,128}$' AND length(base_sha)%2=0),
  export_head_sha text NOT NULL CHECK(export_head_sha~'^[a-f0-9]{40,128}$' AND length(export_head_sha)%2=0),
  branch text NOT NULL CHECK(branch LIKE 'change/%' AND length(branch) BETWEEN 8 AND 100),
  scope text NOT NULL CHECK(scope IN ('full','related')),
  related_document_ids jsonb NOT NULL DEFAULT '[]'::jsonb CHECK(jsonb_typeof(related_document_ids)='array'),
  policy_version bigint NOT NULL CHECK(policy_version>0),
  schema_version text NOT NULL CHECK(schema_version='1.0'),
  instructions_version text NOT NULL CHECK(instructions_version='1.0'),
  manifest jsonb,
  manifest_hash text CHECK(manifest_hash IS NULL OR manifest_hash~'^[a-f0-9]{64}$'),
  storage_key text,
  status text NOT NULL DEFAULT 'PREPARING' CHECK(status IN ('PREPARING','READY','FAILED','EXPIRED','REVOKED')),
  error_code text,
  job_id uuid NOT NULL UNIQUE REFERENCES jobs(id),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  UNIQUE(organization_id,actor_id,idempotency_key),
  UNIQUE(organization_id,id,proposal_id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id),
  CHECK((status='READY' AND manifest IS NOT NULL AND manifest_hash IS NOT NULL AND storage_key IS NOT NULL)
     OR (status<>'READY' AND (manifest IS NULL AND manifest_hash IS NULL AND storage_key IS NULL)
         OR status IN ('EXPIRED','REVOKED')))
);
CREATE INDEX export_bundles_proposal ON export_bundles(organization_id,proposal_id,created_at DESC);
CREATE INDEX export_bundles_expiry ON export_bundles(expires_at) WHERE status IN ('PREPARING','READY');
CREATE INDEX export_bundle_jobs ON jobs(available_at,created_at,id) WHERE kind='EXPORT_BUNDLE' AND state IN ('QUEUED','RUNNING');

CREATE FUNCTION export_bundle_admit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.created_transaction<>txid_current() OR NOT EXISTS(
    SELECT 1 FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
    JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id JOIN jobs j ON j.id=NEW.job_id AND j.organization_id=p.organization_id
    WHERE p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
      AND p.branch=NEW.branch AND p.base_sha=NEW.base_sha AND p.head_sha=NEW.export_head_sha
      AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
      AND r.provider='GITHUB' AND r.default_branch='main'
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE'
      AND (p.owner_id=NEW.actor_id OR p.author_id=NEW.actor_id OR EXISTS(
        SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id
          AND c.proposal_id=p.id AND c.user_id=NEW.actor_id AND c.access='EDIT'))
      AND j.kind='EXPORT_BUNDLE' AND j.state='QUEUED' AND j.payload=jsonb_build_object('bundle_id',NEW.id)
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=NEW.audit_id AND a.organization_id=NEW.organization_id
        AND a.actor_id=NEW.actor_id AND a.entity_id=NEW.proposal_id AND a.action='AI_BUNDLE_EXPORT_RESERVED'
        AND a.operation_id=NEW.id AND a.result='PREPARING')
      AND EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id
        AND e.entity_id=NEW.proposal_id AND e.event_type='AI_BUNDLE_EXPORT_RESERVED')
    FOR SHARE OF p,r,m,u,j
  ) THEN RAISE EXCEPTION 'bundle export requires current editable proposal and atomic reservation'; END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;
CREATE TRIGGER export_bundle_insert BEFORE INSERT ON export_bundles
  FOR EACH ROW EXECUTE FUNCTION export_bundle_admit();

CREATE FUNCTION export_bundle_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.actor_id,NEW.idempotency_key,NEW.request_hash,
         NEW.base_sha,NEW.export_head_sha,NEW.branch,NEW.scope,NEW.related_document_ids,NEW.policy_version,
         NEW.schema_version,NEW.instructions_version,NEW.job_id,NEW.audit_id,NEW.event_id,NEW.expires_at,NEW.created_at)
       IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.actor_id,OLD.idempotency_key,OLD.request_hash,
         OLD.base_sha,OLD.export_head_sha,OLD.branch,OLD.scope,OLD.related_document_ids,OLD.policy_version,
         OLD.schema_version,OLD.instructions_version,OLD.job_id,OLD.audit_id,OLD.event_id,OLD.expires_at,OLD.created_at)
    OR (OLD.status IN ('READY','FAILED','EXPIRED','REVOKED') AND NEW.status<>OLD.status)
    OR (OLD.status='PREPARING' AND NEW.status NOT IN ('PREPARING','READY','FAILED','REVOKED'))
    OR (NEW.status='READY' AND (NEW.manifest IS NULL OR NEW.manifest_hash IS NULL OR NEW.storage_key IS NULL)) THEN
    RAISE EXCEPTION 'bundle export is immutable outside its preparation lifecycle';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER export_bundle_update BEFORE UPDATE ON export_bundles
  FOR EACH ROW EXECUTE FUNCTION export_bundle_update_guard();
CREATE FUNCTION export_bundle_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'bundle export records are durable'; END $$;
CREATE TRIGGER export_bundle_no_delete BEFORE DELETE ON export_bundles
  FOR EACH ROW EXECUTE FUNCTION export_bundle_immutable();
CREATE TRIGGER export_bundle_no_truncate BEFORE TRUNCATE ON export_bundles
  FOR EACH STATEMENT EXECUTE FUNCTION export_bundle_immutable();
