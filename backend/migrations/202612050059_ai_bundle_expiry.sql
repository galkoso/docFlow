-- Keep the immutable export record and manifest after retention, while removing
-- its private archive. Expiry requires the configured worker to delete storage
-- first and is recorded atomically for audit and downstream invalidation.
CREATE OR REPLACE FUNCTION export_bundle_worker_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status='READY' AND NEW.status='EXPIRED' THEN
    IF OLD.expires_at>clock_timestamp() OR NEW.storage_key IS NOT NULL
      OR ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.actor_id,NEW.idempotency_key,NEW.request_hash,
        NEW.base_sha,NEW.export_head_sha,NEW.branch,NEW.scope,NEW.related_document_ids,NEW.policy_version,
        NEW.schema_version,NEW.instructions_version,NEW.manifest,NEW.manifest_hash,NEW.job_id,NEW.audit_id,
        NEW.event_id,NEW.expires_at,NEW.created_at)
        IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.actor_id,OLD.idempotency_key,
        OLD.request_hash,OLD.base_sha,OLD.export_head_sha,OLD.branch,OLD.scope,OLD.related_document_ids,
        OLD.policy_version,OLD.schema_version,OLD.instructions_version,OLD.manifest,OLD.manifest_hash,
        OLD.job_id,OLD.audit_id,OLD.event_id,OLD.expires_at,OLD.created_at) THEN
      RAISE EXCEPTION 'bundle expiry requires elapsed retention and deleted private archive';
    END IF;
    RETURN NEW;
  END IF;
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
  IF NEW.status='REVOKED' AND (NEW.fence_worker IS NULL OR NEW.fence_attempt IS NULL OR NOT EXISTS(
      SELECT 1 FROM jobs j WHERE j.id=NEW.job_id AND j.state='RUNNING'
        AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
        AND j.leased_until>clock_timestamp())) THEN
    RAISE EXCEPTION 'bundle revocation requires its live worker lease';
  END IF;
  RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION export_bundle_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.actor_id,NEW.idempotency_key,NEW.request_hash,
         NEW.base_sha,NEW.export_head_sha,NEW.branch,NEW.scope,NEW.related_document_ids,NEW.policy_version,
         NEW.schema_version,NEW.instructions_version,NEW.job_id,NEW.audit_id,NEW.event_id,NEW.expires_at,NEW.created_at)
       IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.actor_id,OLD.idempotency_key,
         OLD.request_hash,OLD.base_sha,OLD.export_head_sha,OLD.branch,OLD.scope,OLD.related_document_ids,
         OLD.policy_version,OLD.schema_version,OLD.instructions_version,OLD.job_id,OLD.audit_id,OLD.event_id,
         OLD.expires_at,OLD.created_at)
    OR (OLD.status IN ('READY','FAILED','EXPIRED','REVOKED') AND NEW.status<>OLD.status
        AND NOT (OLD.status='READY' AND NEW.status='EXPIRED'))
    OR (OLD.status='PREPARING' AND NEW.status NOT IN ('PREPARING','READY','FAILED','REVOKED'))
    OR (NEW.status='READY' AND (NEW.manifest IS NULL OR NEW.manifest_hash IS NULL OR NEW.storage_key IS NULL))
    OR (OLD.status='READY' AND NEW.status='EXPIRED' AND (NEW.manifest IS DISTINCT FROM OLD.manifest
        OR NEW.manifest_hash IS DISTINCT FROM OLD.manifest_hash OR NEW.storage_key IS NOT NULL)) THEN
    RAISE EXCEPTION 'bundle export is immutable outside its preparation or expiry lifecycle';
  END IF;
  RETURN NEW;
END $$;
