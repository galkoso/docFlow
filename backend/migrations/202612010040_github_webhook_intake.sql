ALTER TABLE repositories ADD COLUMN ref_wake_version bigint NOT NULL DEFAULT 0 CHECK(ref_wake_version>=0);
ALTER TABLE proposal_ref_poll ADD COLUMN wake_version bigint NOT NULL DEFAULT 0 CHECK(wake_version>=0);
CREATE FUNCTION repository_ref_wake_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='INSERT' THEN
  IF NEW.ref_wake_version<>0 THEN RAISE EXCEPTION 'repository wake starts at zero'; END IF;
 ELSIF NEW.ref_wake_version<>OLD.ref_wake_version AND (pg_trigger_depth()<2 OR NEW.ref_wake_version<>OLD.ref_wake_version+1) THEN
  RAISE EXCEPTION 'repository wake requires its intake transition';
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER repository_ref_wake_guard BEFORE INSERT OR UPDATE ON repositories FOR EACH ROW EXECUTE FUNCTION repository_ref_wake_guard();
CREATE TABLE github_webhook_deliveries (
 delivery_id uuid PRIMARY KEY,
 remote_id bigint NOT NULL CHECK(remote_id>0),
 installation_id bigint NOT NULL CHECK(installation_id>0),
 payload_hash text NOT NULL CHECK(payload_hash~'^[a-f0-9]{64}$'),
 event_type text NOT NULL CHECK(event_type IN ('push','create','delete','pull_request','repository')),
 created_transaction bigint NOT NULL DEFAULT txid_current(),
 received_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE github_webhook_targets (
 delivery_id uuid NOT NULL REFERENCES github_webhook_deliveries(delivery_id),
 organization_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 configuration_version bigint NOT NULL CHECK(configuration_version>=0),
 wake_version bigint NOT NULL CHECK(wake_version>0),
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 PRIMARY KEY(delivery_id,repository_id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
CREATE FUNCTION github_webhook_target_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM github_webhook_deliveries d JOIN repositories r ON r.id=NEW.repository_id AND r.organization_id=NEW.organization_id
  WHERE d.delivery_id=NEW.delivery_id AND d.created_transaction=txid_current() AND r.provider='GITHUB' AND r.default_branch='main'
   AND ltrim(r.remote_id,'0+')=d.remote_id::text AND ltrim(r.installation_id,'0+')=d.installation_id::text
   AND r.ref_configuration_version=NEW.configuration_version FOR UPDATE OF r) THEN RAISE EXCEPTION 'webhook wake requires its current registered connection and new receipt'; END IF;
 UPDATE repositories SET ref_wake_version=ref_wake_version+1 WHERE id=NEW.repository_id AND organization_id=NEW.organization_id RETURNING ref_wake_version INTO NEW.wake_version;
 RETURN NEW;
END $$;
CREATE TRIGGER github_webhook_target_guard BEFORE INSERT ON github_webhook_targets FOR EACH ROW EXECUTE FUNCTION github_webhook_target_guard();
CREATE FUNCTION github_webhook_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_TABLE_NAME='github_webhook_deliveries' THEN
  IF NOT EXISTS(SELECT 1 FROM github_webhook_targets WHERE delivery_id=NEW.delivery_id) THEN RAISE EXCEPTION 'webhook receipt requires its atomic registered targets'; END IF;
 ELSE
  IF NOT EXISTS(SELECT 1 FROM github_webhook_deliveries d JOIN repositories r ON r.id=NEW.repository_id AND r.organization_id=NEW.organization_id
   JOIN audit_events a ON a.id=NEW.audit_id JOIN outbox e ON e.id=NEW.event_id
   WHERE d.delivery_id=NEW.delivery_id AND r.ref_wake_version=NEW.wake_version AND r.ref_configuration_version=NEW.configuration_version
    AND a.organization_id=NEW.organization_id AND a.actor_id IS NULL AND a.operation_id IS NULL AND a.action='GITHUB_WEBHOOK_ACCEPTED'
    AND a.entity_id=NEW.repository_id AND a.before_ref IS NULL AND a.after_ref=NEW.delivery_id::text AND a.result='QUEUED'
    AND e.organization_id=NEW.organization_id AND e.event_type='GITHUB_WEBHOOK_ACCEPTED' AND e.entity_id=NEW.repository_id
    AND e.payload=jsonb_build_object('delivery_id',NEW.delivery_id,'payload_hash',d.payload_hash,'wake_version',NEW.wake_version)
  ) THEN RAISE EXCEPTION 'webhook target requires its exact wake, audit and event'; END IF;
 END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER github_webhook_receipt_complete AFTER INSERT ON github_webhook_deliveries DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION github_webhook_complete();
CREATE CONSTRAINT TRIGGER github_webhook_target_complete AFTER INSERT ON github_webhook_targets DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION github_webhook_complete();
CREATE TRIGGER github_webhook_receipt_immutable BEFORE UPDATE OR DELETE ON github_webhook_deliveries FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER github_webhook_receipt_no_truncate BEFORE TRUNCATE ON github_webhook_deliveries FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER github_webhook_target_immutable BEFORE UPDATE OR DELETE ON github_webhook_targets FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER github_webhook_target_no_truncate BEFORE TRUNCATE ON github_webhook_targets FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE INDEX github_webhook_received ON github_webhook_deliveries(received_at,delivery_id);
CREATE INDEX github_webhook_repository ON github_webhook_targets(organization_id,repository_id,delivery_id);
