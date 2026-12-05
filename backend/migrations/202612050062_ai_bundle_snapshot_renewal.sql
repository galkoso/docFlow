-- Retain the non-Git proposal context and scope with each bundle so regeneration
-- can reproduce the exact review input after archive expiry.
ALTER TABLE export_bundles
  ADD COLUMN proposal_context jsonb NOT NULL DEFAULT '{}'::jsonb
    CHECK(jsonb_typeof(proposal_context)='object' AND octet_length(proposal_context::text)<=1048576),
  ADD COLUMN renewal_of uuid REFERENCES export_bundles(id),
  ADD CONSTRAINT export_bundle_not_self_renewal CHECK(renewal_of IS NULL OR renewal_of<>id);

CREATE FUNCTION export_bundle_renewal_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF ROW(NEW.proposal_context,NEW.renewal_of)
    IS DISTINCT FROM ROW(OLD.proposal_context,OLD.renewal_of) THEN
    RAISE EXCEPTION 'bundle snapshot context and renewal source are immutable';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER export_bundle_renewal_update BEFORE UPDATE ON export_bundles
  FOR EACH ROW EXECUTE FUNCTION export_bundle_renewal_immutable();

CREATE OR REPLACE FUNCTION export_bundle_admit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.created_transaction<>txid_current() OR NOT EXISTS(
    SELECT 1 FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
    JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id JOIN jobs j ON j.id=NEW.job_id AND j.organization_id=p.organization_id
    WHERE p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
      AND p.branch=NEW.branch AND (NEW.renewal_of IS NOT NULL OR p.base_sha=NEW.base_sha)
      AND ((NEW.renewal_of IS NULL AND p.head_sha=NEW.export_head_sha)
        OR (NEW.renewal_of IS NOT NULL AND EXISTS(
          SELECT 1 FROM export_bundles source WHERE source.id=NEW.renewal_of
            AND source.organization_id=NEW.organization_id AND source.proposal_id=NEW.proposal_id
            AND source.status='EXPIRED' AND source.expires_at<=clock_timestamp()
            AND source.branch=NEW.branch AND source.base_sha=NEW.base_sha
            AND source.export_head_sha=NEW.export_head_sha AND source.scope=NEW.scope
            AND source.related_document_ids=NEW.related_document_ids
            AND source.policy_version=NEW.policy_version
            AND source.proposal_context=NEW.proposal_context AND source.manifest IS NOT NULL
            AND source.storage_key IS NULL)))
      AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
      AND r.provider='GITHUB' AND r.default_branch='main'
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN') AND u.status='ACTIVE'
      AND (p.owner_id=NEW.actor_id OR p.author_id=NEW.actor_id OR EXISTS(
        SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id
          AND c.proposal_id=p.id AND c.user_id=NEW.actor_id AND c.access='EDIT'))
      AND j.kind='EXPORT_BUNDLE' AND j.state='QUEUED' AND j.payload=jsonb_build_object('bundle_id',NEW.id)
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=NEW.audit_id AND a.organization_id=NEW.organization_id
        AND a.actor_id=NEW.actor_id AND a.entity_id=NEW.proposal_id AND a.action='AI_BUNDLE_EXPORT_RESERVED'
        AND a.operation_id IS NULL AND a.after_ref=NEW.id::text AND a.result='PREPARING')
      AND EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id
        AND e.entity_id=NEW.proposal_id AND e.event_type='AI_BUNDLE_EXPORT_RESERVED')
    FOR SHARE OF p,r,m,u,j
  ) THEN RAISE EXCEPTION 'bundle export requires current editable proposal and atomic reservation'; END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;

CREATE OR REPLACE FUNCTION export_bundle_worker_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF OLD.status='READY' AND NEW.status='EXPIRED' THEN
    IF OLD.expires_at>clock_timestamp() OR NEW.storage_key IS NOT NULL
      OR ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.actor_id,NEW.idempotency_key,NEW.request_hash,
        NEW.base_sha,NEW.export_head_sha,NEW.branch,NEW.scope,NEW.related_document_ids,NEW.policy_version,
        NEW.schema_version,NEW.instructions_version,NEW.manifest,NEW.manifest_hash,NEW.proposal_context,
        NEW.renewal_of,NEW.job_id,NEW.audit_id,NEW.event_id,NEW.expires_at,NEW.created_at)
        IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.actor_id,OLD.idempotency_key,
        OLD.request_hash,OLD.base_sha,OLD.export_head_sha,OLD.branch,OLD.scope,OLD.related_document_ids,
        OLD.policy_version,OLD.schema_version,OLD.instructions_version,OLD.manifest,OLD.manifest_hash,
        OLD.proposal_context,OLD.renewal_of,OLD.job_id,OLD.audit_id,OLD.event_id,OLD.expires_at,OLD.created_at) THEN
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
        AND p.branch=NEW.branch AND (NEW.renewal_of IS NOT NULL OR p.base_sha=NEW.base_sha)
        AND ((NEW.renewal_of IS NULL AND p.head_sha=NEW.export_head_sha)
          OR (NEW.renewal_of IS NOT NULL AND EXISTS(SELECT 1 FROM export_bundles source
            WHERE source.id=NEW.renewal_of AND source.status='EXPIRED'
              AND source.organization_id=NEW.organization_id AND source.proposal_id=NEW.proposal_id
              AND source.base_sha=NEW.base_sha AND source.export_head_sha=NEW.export_head_sha
              AND source.scope=NEW.scope AND source.related_document_ids=NEW.related_document_ids
              AND source.proposal_context=NEW.proposal_context)))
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
