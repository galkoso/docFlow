-- Lease-fenced publication for AI bundle creation. A worker may publish a READY
-- bundle only while it owns the live job lease and the proposal anchors match.
ALTER TABLE export_bundles
  ADD COLUMN fence_worker uuid,
  ADD COLUMN fence_attempt integer,
  ADD COLUMN completed_at timestamptz,
  ADD COLUMN file_count integer CHECK(file_count IS NULL OR file_count BETWEEN 0 AND 1000),
  ADD COLUMN archive_bytes bigint CHECK(archive_bytes IS NULL OR archive_bytes BETWEEN 0 AND 52428800),
  ADD COLUMN character_count bigint CHECK(character_count IS NULL OR character_count >= 0),
  ADD CONSTRAINT export_bundle_fence_pair CHECK((fence_worker IS NULL)=(fence_attempt IS NULL));

CREATE FUNCTION export_bundle_worker_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status<>'PREPARING' OR NEW.status NOT IN ('PREPARING','READY','FAILED','REVOKED') THEN
    RAISE EXCEPTION 'bundle export is outside preparation';
  END IF;
  IF NEW.status='READY' OR NEW.status='FAILED' THEN
    IF NEW.fence_worker IS NULL OR NEW.fence_attempt IS NULL OR NOT EXISTS(
      SELECT 1 FROM jobs j JOIN proposals p ON p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
      JOIN organizations o ON o.id=NEW.organization_id
      WHERE j.id=NEW.job_id AND j.kind='EXPORT_BUNDLE' AND j.state='RUNNING'
        AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
        AND j.leased_until>clock_timestamp() AND j.payload=jsonb_build_object('bundle_id',NEW.id)
        AND p.branch=NEW.branch AND p.base_sha=NEW.base_sha AND p.head_sha=NEW.export_head_sha
        AND o.policy_version=NEW.policy_version
    ) THEN RAISE EXCEPTION 'bundle worker lease or pinned proposal context changed'; END IF;
    IF NEW.status='READY' AND (NEW.manifest IS NULL OR NEW.manifest_hash IS NULL OR NEW.storage_key IS NULL
       OR NEW.completed_at IS NULL OR NEW.file_count IS NULL OR NEW.archive_bytes IS NULL OR NEW.character_count IS NULL) THEN
      RAISE EXCEPTION 'ready bundle is missing verified archive evidence'; END IF;
    IF NEW.status='FAILED' AND (NEW.error_code IS NULL OR NEW.manifest IS NOT NULL OR NEW.storage_key IS NOT NULL) THEN
      RAISE EXCEPTION 'failed bundle has invalid failure evidence'; END IF;
  END IF;
  IF NEW.status='REVOKED' AND (NEW.fence_worker IS NULL OR NEW.fence_attempt IS NULL OR NOT EXISTS(SELECT 1 FROM jobs j WHERE j.id=NEW.job_id AND j.state='RUNNING' AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt AND j.leased_until>clock_timestamp())) THEN
    RAISE EXCEPTION 'bundle revocation requires its live worker lease';
  END IF;
  RETURN NEW;
END $$;
DROP TRIGGER export_bundle_update ON export_bundles;
CREATE TRIGGER export_bundle_update BEFORE UPDATE ON export_bundles
  FOR EACH ROW EXECUTE FUNCTION export_bundle_worker_update_guard();

CREATE FUNCTION export_bundle_job_scope() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.kind='EXPORT_BUNDLE' AND (TG_OP='DELETE' OR
    ROW(NEW.id,NEW.organization_id,NEW.operation_id,NEW.kind,NEW.payload,NEW.max_attempts,NEW.created_at)
      IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.operation_id,OLD.kind,OLD.payload,OLD.max_attempts,OLD.created_at) OR
    (OLD.state IN ('SUCCEEDED','FAILED','CANCELLED') AND NEW.state<>OLD.state)) THEN
    RAISE EXCEPTION 'bundle job scope is immutable';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER export_bundle_job_scope BEFORE UPDATE OR DELETE ON jobs
  FOR EACH ROW EXECUTE FUNCTION export_bundle_job_scope();
CREATE FUNCTION export_bundle_job_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.kind='EXPORT_BUNDLE' AND NOT EXISTS(SELECT 1 FROM export_bundles b WHERE b.job_id=NEW.id
    AND b.organization_id=NEW.organization_id AND b.id::text=NEW.payload->>'bundle_id'
    AND ((NEW.state='SUCCEEDED' AND b.status='READY') OR (NEW.state='FAILED' AND b.status='FAILED')
      OR NEW.state IN ('QUEUED','RUNNING','CANCELLED'))) THEN
    RAISE EXCEPTION 'bundle job state requires matching durable export record';
  END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER export_bundle_job_complete AFTER INSERT OR UPDATE ON jobs
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION export_bundle_job_complete();
