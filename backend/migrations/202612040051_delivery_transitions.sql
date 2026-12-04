-- Delivery claims are separate, append-only decisions. A qualified reviewer
-- attests to the linked external evidence; proposal merge alone proves neither
-- implementation nor release.
CREATE TABLE proposal_delivery_actions (
  id uuid PRIMARY KEY,
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  request_id uuid NOT NULL,
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  from_status text NOT NULL CHECK(from_status IN ('PLANNED','IMPLEMENTED','RELEASED')),
  to_status text NOT NULL CHECK(to_status IN ('PLANNED','IMPLEMENTED','RELEASED')),
  expected_version bigint NOT NULL CHECK(expected_version>0),
  resulting_version bigint NOT NULL CHECK(resulting_version=expected_version+1 OR
        (from_status='PLANNED' AND to_status='PLANNED' AND planned_explicit AND resulting_version=expected_version)),
  evidence_reference text,
  planned_explicit boolean NOT NULL DEFAULT false,
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  UNIQUE(organization_id,request_id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id),
  CHECK(to_status<>'IMPLEMENTED' OR evidence_reference IS NOT NULL),
  CHECK(to_status<>'RELEASED' OR evidence_reference IS NOT NULL),
  CHECK(to_status<>'PLANNED' OR planned_explicit)
);
CREATE INDEX proposal_delivery_history ON proposal_delivery_actions(organization_id,proposal_id,created_at,id);

CREATE FUNCTION proposal_delivery_action_admit() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE p proposals%ROWTYPE; m memberships%ROWTYPE; required_domain text;
BEGIN
  SELECT * INTO p FROM proposals WHERE organization_id=NEW.organization_id AND id=NEW.proposal_id FOR UPDATE;
  SELECT * INTO m FROM memberships WHERE organization_id=NEW.organization_id AND user_id=NEW.actor_id FOR SHARE;
  required_domain:=CASE WHEN NEW.to_status='IMPLEMENTED' THEN 'DEVELOPMENT' ELSE 'PRODUCT' END;
  IF p.id IS NULL OR m.user_id IS NULL OR m.role NOT IN ('REVIEWER','MAINTAINER','ADMIN')
     OR NOT required_domain=ANY(m.review_domains)
     OR NOT EXISTS(SELECT 1 FROM users WHERE id=NEW.actor_id AND status='ACTIVE')
     OR p.author_id=NEW.actor_id
     OR p.delivery_status<>NEW.from_status OR p.version<>NEW.expected_version
     OR p.version=9223372036854775807 OR NEW.created_transaction<>txid_current()
     OR (NEW.from_status=NEW.to_status AND NOT (NEW.from_status='PLANNED' AND NEW.planned_explicit))
     OR (NEW.to_status='IMPLEMENTED' AND NEW.from_status='RELEASED')
     OR (NEW.to_status='RELEASED' AND NEW.from_status<>'IMPLEMENTED')
     OR (NEW.to_status='PLANNED' AND (NOT NEW.planned_explicit OR NEW.from_status='RELEASED'))
     OR (NEW.to_status IN ('IMPLEMENTED','RELEASED') AND
         (NEW.evidence_reference IS NULL OR length(NEW.evidence_reference)>2000 OR
          NEW.evidence_reference !~ '^https://[^[:space:][:cntrl:]]+$')) THEN
    RAISE EXCEPTION 'delivery transition requires current qualified reviewer evidence';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER proposal_delivery_action_admit BEFORE INSERT ON proposal_delivery_actions
  FOR EACH ROW EXECUTE FUNCTION proposal_delivery_action_admit();

CREATE FUNCTION proposal_delivery_action_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'proposal delivery history is append-only'; END $$;
CREATE TRIGGER proposal_delivery_action_immutable BEFORE UPDATE OR DELETE ON proposal_delivery_actions
  FOR EACH ROW EXECUTE FUNCTION proposal_delivery_action_immutable();
CREATE TRIGGER proposal_delivery_action_no_truncate BEFORE TRUNCATE ON proposal_delivery_actions
  FOR EACH STATEMENT EXECUTE FUNCTION proposal_delivery_action_immutable();

CREATE FUNCTION proposal_delivery_action_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM proposals p WHERE p.organization_id=NEW.organization_id AND p.id=NEW.proposal_id
      AND p.delivery_status=NEW.to_status AND p.version=NEW.resulting_version)
     OR NOT EXISTS(SELECT 1 FROM audit_events a WHERE a.id=NEW.audit_id AND a.organization_id=NEW.organization_id
      AND a.actor_id=NEW.actor_id AND a.entity_id=NEW.proposal_id AND a.action='PROPOSAL_DELIVERY_CHANGED'
      AND a.after_ref=NEW.to_status AND a.result='ACCEPTED')
     OR NOT EXISTS(SELECT 1 FROM outbox e WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id
      AND e.entity_id=NEW.proposal_id AND e.event_type='PROPOSAL_DELIVERY_CHANGED'
      AND e.payload=jsonb_build_object('action_id',NEW.id,'from_status',NEW.from_status,
        'to_status',NEW.to_status,'evidence_reference',NEW.evidence_reference,
        'resulting_version',NEW.resulting_version)) THEN
    RAISE EXCEPTION 'delivery transition requires atomic proposal, audit and outbox updates';
  END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER proposal_delivery_action_complete AFTER INSERT ON proposal_delivery_actions
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION proposal_delivery_action_complete();

CREATE FUNCTION proposal_delivery_update_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.delivery_status IS DISTINCT FROM OLD.delivery_status AND NOT EXISTS(
    SELECT 1 FROM proposal_delivery_actions a WHERE a.organization_id=OLD.organization_id
      AND a.proposal_id=OLD.id AND a.created_transaction=txid_current()
      AND a.from_status=OLD.delivery_status AND a.to_status=NEW.delivery_status
      AND a.expected_version=OLD.version AND a.resulting_version=NEW.version
  ) THEN RAISE EXCEPTION 'delivery status update requires an admitted delivery action'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER proposal_delivery_update_guard BEFORE UPDATE OF delivery_status ON proposals
  FOR EACH ROW EXECUTE FUNCTION proposal_delivery_update_guard();
