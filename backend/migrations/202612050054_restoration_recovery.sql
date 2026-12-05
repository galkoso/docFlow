-- Bounded, admin-authorized observation recovery for uncertain inverse commits.
CREATE TABLE restoration_recoveries (
  organization_id uuid NOT NULL REFERENCES organizations(id),
  request_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  operation_id uuid NOT NULL REFERENCES proposal_restorations(operation_id),
  actor_id uuid NOT NULL REFERENCES users(id),
  request_hash text NOT NULL CHECK(request_hash~'^[a-f0-9]{64}$'),
  previous_attempts integer NOT NULL CHECK(previous_attempts>=0),
  previous_max_attempts integer NOT NULL CHECK(previous_max_attempts>0),
  max_attempts integer NOT NULL CHECK(max_attempts::bigint=previous_max_attempts::bigint+8),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  PRIMARY KEY(organization_id,request_id),
  UNIQUE(operation_id,max_attempts),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id)
);
CREATE INDEX restoration_recovery_quota ON restoration_recoveries(organization_id,created_at,actor_id);
CREATE FUNCTION restoration_recovery_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.created_transaction<>txid_current() OR NOT EXISTS(
    SELECT 1 FROM proposal_restorations x JOIN jobs j ON j.id=x.job_id
    JOIN git_operations o ON o.id=x.operation_id
    JOIN memberships m ON m.organization_id=x.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id
    WHERE x.operation_id=NEW.operation_id AND x.organization_id=NEW.organization_id
      AND x.proposal_id=NEW.proposal_id AND x.request_hash=NEW.request_hash
      AND j.kind='RESTORE_PROPOSAL' AND j.state='FAILED' AND j.attempts=NEW.previous_attempts
      AND j.max_attempts=NEW.previous_max_attempts AND j.lease_owner IS NULL AND j.leased_until IS NULL
      AND o.kind='REVERT' AND o.state='UNKNOWN' AND m.role='ADMIN' AND u.status='ACTIVE'
      AND EXISTS(SELECT 1 FROM restoration_writes w WHERE w.operation_id=x.operation_id AND w.phase='COMMIT_STARTED')
      AND NOT EXISTS(SELECT 1 FROM restoration_results r WHERE r.operation_id=x.operation_id)
    FOR SHARE OF x,j,o,m,u
  ) THEN RAISE EXCEPTION 'restoration recovery requires stopped uncertain commit and active admin'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER restoration_recovery_admit BEFORE INSERT ON restoration_recoveries
  FOR EACH ROW EXECUTE FUNCTION restoration_recovery_insert();
CREATE TRIGGER restoration_recovery_immutable BEFORE UPDATE OR DELETE ON restoration_recoveries
  FOR EACH ROW EXECUTE FUNCTION restoration_intent_immutable();
CREATE TRIGGER restoration_recovery_no_truncate BEFORE TRUNCATE ON restoration_recoveries
  FOR EACH STATEMENT EXECUTE FUNCTION restoration_intent_immutable();

CREATE FUNCTION restoration_recovery_scope() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE recovery boolean;
BEGIN
  IF TG_TABLE_NAME='jobs' AND OLD.kind='RESTORE_PROPOSAL' THEN
    recovery:=OLD.state='FAILED' AND NEW.state='QUEUED' AND NEW.attempts=OLD.attempts
      AND NEW.max_attempts::bigint=OLD.max_attempts::bigint+8 AND NEW.lease_owner IS NULL AND NEW.leased_until IS NULL
      AND EXISTS(SELECT 1 FROM restoration_recoveries r WHERE r.operation_id=OLD.operation_id
        AND r.previous_attempts=OLD.attempts AND r.previous_max_attempts=OLD.max_attempts
        AND r.max_attempts=NEW.max_attempts AND r.created_transaction=txid_current());
    IF ROW(NEW.id,NEW.organization_id,NEW.operation_id,NEW.kind,NEW.payload,NEW.created_at)
       IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.operation_id,OLD.kind,OLD.payload,OLD.created_at)
       OR (NEW.max_attempts<>OLD.max_attempts AND NOT recovery)
       OR (OLD.state IN ('SUCCEEDED','CANCELLED','FAILED') AND NEW.state<>OLD.state AND NOT recovery) THEN
      RAISE EXCEPTION 'restoration job changes require recovery journal'; END IF;
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER restoration_recovery_job_scope BEFORE UPDATE ON jobs
  FOR EACH ROW EXECUTE FUNCTION restoration_recovery_scope();
CREATE FUNCTION restoration_recovery_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM proposal_restorations x JOIN jobs j ON j.id=x.job_id
    JOIN git_operations o ON o.id=x.operation_id WHERE x.operation_id=NEW.operation_id
      AND j.state='QUEUED' AND j.attempts=NEW.previous_attempts AND j.max_attempts=NEW.max_attempts
      AND j.lease_owner IS NULL AND j.leased_until IS NULL AND o.state='UNKNOWN'
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.organization_id=NEW.organization_id
        AND a.actor_id=NEW.actor_id AND a.entity_id=NEW.proposal_id AND a.operation_id=NEW.operation_id
        AND a.action='PROPOSAL_RESTORATION_RECOVERY_QUEUED' AND a.result='OBSERVE_STARTED'
        AND a.after_ref=NEW.request_id::text)) THEN
    RAISE EXCEPTION 'restoration recovery requires atomic job and admin audit'; END IF;
  RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER restoration_recovery_complete AFTER INSERT ON restoration_recoveries
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION restoration_recovery_complete();
