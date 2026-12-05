-- Bundle reservations are not Git mutations, so their audit operation_id stays
-- NULL. Bind the audit event to the bundle through its immutable after_ref.
CREATE OR REPLACE FUNCTION export_bundle_admit() RETURNS trigger LANGUAGE plpgsql AS $$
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
        AND a.operation_id IS NULL AND a.after_ref=NEW.id::text AND a.result='PREPARING')
      AND EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id
        AND e.entity_id=NEW.proposal_id AND e.event_type='AI_BUNDLE_EXPORT_RESERVED')
    FOR SHARE OF p,r,m,u,j
  ) THEN RAISE EXCEPTION 'bundle export requires current editable proposal and atomic reservation'; END IF;
  NEW.created_transaction:=txid_current();
  RETURN NEW;
END $$;
