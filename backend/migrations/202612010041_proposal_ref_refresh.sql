-- Explicit refresh is a durable observation request, never authority to write Git.
ALTER TABLE proposal_ref_poll ADD COLUMN refresh_version bigint NOT NULL DEFAULT 0 CHECK(refresh_version>=0);
ALTER TABLE proposal_ref_poll ADD COLUMN observed_refresh_version bigint NOT NULL DEFAULT 0 CHECK(observed_refresh_version>=0 AND observed_refresh_version<=refresh_version);
CREATE TABLE proposal_ref_refresh (
 id uuid PRIMARY KEY,
 generation bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
 organization_id uuid NOT NULL,
 proposal_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 actor_id uuid NOT NULL REFERENCES users(id),
 idempotency_key text NOT NULL CHECK(octet_length(idempotency_key) BETWEEN 1 AND 200),
 repository_version bigint NOT NULL CHECK(repository_version>=0),
 requested_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 UNIQUE(actor_id,idempotency_key),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
CREATE FUNCTION proposal_ref_refresh_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
  JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=NEW.actor_id JOIN users u ON u.id=m.user_id
  WHERE p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id AND p.repository_id=NEW.repository_id
   AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND u.status='ACTIVE'
   AND r.provider='GITHUB' AND r.default_branch='main' AND r.ref_configuration_version=NEW.repository_version
  FOR SHARE OF p,r,m,u) THEN RAISE EXCEPTION 'refresh requires current readable proposal and registered connection'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER proposal_ref_refresh_guard BEFORE INSERT ON proposal_ref_refresh FOR EACH ROW EXECUTE FUNCTION proposal_ref_refresh_guard();
CREATE FUNCTION proposal_ref_refresh_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM audit_events a JOIN outbox e ON e.id=NEW.event_id WHERE a.id=NEW.audit_id
  AND a.organization_id=NEW.organization_id AND a.actor_id=NEW.actor_id AND a.operation_id IS NULL
  AND a.action='PROPOSAL_REF_REFRESH_REQUESTED' AND a.entity_id=NEW.proposal_id AND a.before_ref IS NULL AND a.after_ref=NEW.id::text AND a.result='QUEUED'
  AND e.organization_id=NEW.organization_id AND e.event_type='PROPOSAL_REF_REFRESH_REQUESTED' AND e.entity_id=NEW.proposal_id
  AND e.payload=jsonb_build_object('request_id',NEW.id,'generation',NEW.generation)
 ) THEN RAISE EXCEPTION 'refresh requires its exact audit and event'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER proposal_ref_refresh_complete AFTER INSERT ON proposal_ref_refresh DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION proposal_ref_refresh_complete();
CREATE TRIGGER proposal_ref_refresh_immutable BEFORE UPDATE OR DELETE ON proposal_ref_refresh FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER proposal_ref_refresh_no_truncate BEFORE TRUNCATE ON proposal_ref_refresh FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE INDEX proposal_ref_refresh_pending ON proposal_ref_refresh(proposal_id,generation DESC);
CREATE INDEX proposal_ref_refresh_quota ON proposal_ref_refresh(organization_id,requested_at,actor_id);

-- Ref evidence remains exact after publication; only delivery bookkeeping moves.
CREATE FUNCTION ref_sync_event_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM proposal_ref_refresh WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM proposal_ref_observations WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM github_webhook_targets WHERE event_id=OLD.id) THEN
  IF TG_OP='DELETE' THEN RAISE EXCEPTION 'ref event is durable'; END IF;
  IF ROW(NEW.id,NEW.organization_id,NEW.event_type,NEW.entity_id,NEW.payload,NEW.created_at)
    IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.event_type,OLD.entity_id,OLD.payload,OLD.created_at)
    OR (OLD.sent_at IS NOT NULL AND NEW.sent_at IS DISTINCT FROM OLD.sent_at) THEN RAISE EXCEPTION 'ref event scope is immutable'; END IF;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
END $$;
CREATE TRIGGER ref_sync_event_guard BEFORE UPDATE OR DELETE ON outbox FOR EACH ROW EXECUTE FUNCTION ref_sync_event_guard();
