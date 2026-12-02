-- Provider facts change availability and workflow, never human approval/release.
ALTER TABLE proposals ADD COLUMN provider_review_blocked boolean NOT NULL DEFAULT false;
ALTER TABLE proposals ADD COLUMN last_provider_transition_id uuid;

CREATE FUNCTION provider_workflow_kind(s text,b boolean,h uuid,e jsonb) RETURNS text LANGUAGE sql IMMUTABLE AS $$
 SELECT CASE
  WHEN s IN ('PROVISIONING','MERGING','MERGED') THEN NULL
  WHEN e->>'state'='MERGED' THEN 'MERGED'
  WHEN e->>'state'='CLOSED' AND s<>'CLOSED' THEN 'CLOSED'
  WHEN e->>'state' IN ('MISSING','MERGE_UNCONFIRMED') AND (NOT b OR h IS NOT NULL OR s='APPROVED') THEN 'INVALIDATED'
  WHEN e->>'state'='OPEN' AND b THEN 'RECOVERED'
 END
$$;
CREATE FUNCTION provider_workflow_frame(p proposals) RETURNS jsonb LANGUAGE sql IMMUTABLE AS $$
 SELECT jsonb_build_object('version',p.version,'state',p.state,'head_sha',p.head_sha,'target_sha',p.target_sha,
  'base_sha',p.base_sha,'delivery_status',p.delivery_status,'blocked',p.provider_review_blocked,'snapshot',p.active_review_snapshot_id)
$$;
-- This function grants no authority to a submitted observation id. Admission
-- always resolves the latest completed observation for the current binding.
CREATE FUNCTION provider_workflow_source(o uuid,pid uuid) RETURNS uuid LANGUAGE sql STABLE AS $$
 SELECT v.id FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
 JOIN proposal_pr_poll q ON q.proposal_id=p.id AND q.organization_id=p.organization_id AND q.repository_id=p.repository_id
 JOIN proposal_pr_observations v ON v.id=q.last_observation AND v.organization_id=p.organization_id AND v.proposal_id=p.id AND v.repository_id=p.repository_id
 WHERE p.id=pid AND p.organization_id=o AND p.version<9223372036854775807
  AND q.worker IS NULL AND q.reason='OBSERVED' AND q.checked_at>clock_timestamp()-interval '90 seconds'
  AND q.fingerprint=v.fingerprint AND q.scope=v.scope AND v.scope=pr_lifecycle_scope(o,pid,p.repository_id)
  AND q.wake_version=r.ref_wake_version AND q.observed_refresh_version=q.refresh_version
  AND NOT EXISTS(SELECT 1 FROM proposal_ref_refresh f WHERE f.proposal_id=p.id AND f.generation>q.observed_refresh_version)
  AND provider_workflow_kind(p.state,p.provider_review_blocked,p.active_review_snapshot_id,v.evidence) IS NOT NULL
  AND NOT EXISTS(SELECT 1 FROM git_operations g WHERE g.organization_id=o AND g.proposal_id=pid
   AND g.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND g.state IN ('PENDING','RUNNING','UNKNOWN'))
$$;
CREATE TABLE provider_workflow_transitions (
 id uuid PRIMARY KEY,
 organization_id uuid NOT NULL,
 proposal_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 observation_id uuid NOT NULL UNIQUE REFERENCES proposal_pr_observations(id),
 kind text NOT NULL CHECK(kind IN ('CLOSED','MERGED','INVALIDATED','RECOVERED')),
 before_frame jsonb NOT NULL,
 after_frame jsonb NOT NULL,
 created_transaction bigint NOT NULL,
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 UNIQUE(organization_id,proposal_id,id),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
ALTER TABLE proposals ADD FOREIGN KEY(organization_id,id,last_provider_transition_id)
 REFERENCES provider_workflow_transitions(organization_id,proposal_id,id) DEFERRABLE INITIALLY DEFERRED;
CREATE FUNCTION provider_workflow_admit() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE p proposals%ROWTYPE; e jsonb;
BEGIN
 SELECT * INTO p FROM proposals WHERE id=NEW.proposal_id AND organization_id=NEW.organization_id FOR UPDATE;
 PERFORM q.proposal_id FROM proposal_pr_poll q WHERE q.proposal_id=p.id FOR UPDATE;
 PERFORM r.id FROM repositories r JOIN proposal_pull_requests b ON b.repository_id=r.id AND b.organization_id=r.organization_id
  WHERE r.id=p.repository_id AND r.organization_id=p.organization_id AND b.proposal_id=p.id FOR SHARE OF r,b;
 IF p.id IS NULL OR p.repository_id<>NEW.repository_id OR NEW.observation_id IS DISTINCT FROM provider_workflow_source(p.organization_id,p.id)
  THEN RAISE EXCEPTION 'provider workflow requires its current available observation'; END IF;
 SELECT evidence INTO e FROM proposal_pr_observations WHERE id=NEW.observation_id;
 NEW.kind:=provider_workflow_kind(p.state,p.provider_review_blocked,p.active_review_snapshot_id,e);
 NEW.before_frame:=provider_workflow_frame(p);
 NEW.after_frame:=NEW.before_frame || jsonb_build_object('version',p.version+1,'snapshot',NULL,
  'state',CASE WHEN NEW.kind IN ('CLOSED','MERGED') THEN NEW.kind WHEN p.state='APPROVED' THEN 'IN_REVIEW' ELSE p.state END,
  'blocked',NEW.kind<>'RECOVERED',
  'head_sha',CASE WHEN NEW.kind IN ('CLOSED','MERGED','RECOVERED') THEN e->>'head_sha' ELSE p.head_sha END,
  'target_sha',CASE WHEN NEW.kind='MERGED' THEN e->>'main_sha' ELSE p.target_sha END);
 NEW.created_transaction:=txid_current();
 NEW.created_at:=clock_timestamp();
 RETURN NEW;
END $$;
CREATE TRIGGER provider_workflow_admit BEFORE INSERT ON provider_workflow_transitions FOR EACH ROW EXECUTE FUNCTION provider_workflow_admit();
CREATE FUNCTION proposal_provider_workflow_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='INSERT' THEN
  IF NEW.provider_review_blocked OR NEW.last_provider_transition_id IS NOT NULL THEN RAISE EXCEPTION 'initial provider workflow must be empty'; END IF;
 ELSIF ROW(NEW.provider_review_blocked,NEW.last_provider_transition_id) IS DISTINCT FROM ROW(OLD.provider_review_blocked,OLD.last_provider_transition_id) THEN
  IF NEW.last_provider_transition_id IS NOT DISTINCT FROM OLD.last_provider_transition_id OR NOT EXISTS(
   SELECT 1 FROM provider_workflow_transitions t WHERE t.id=NEW.last_provider_transition_id AND t.organization_id=NEW.organization_id
    AND t.proposal_id=NEW.id AND t.repository_id=NEW.repository_id AND t.created_transaction=txid_current()
    AND t.before_frame=provider_workflow_frame(OLD) AND t.after_frame=provider_workflow_frame(NEW))
   THEN RAISE EXCEPTION 'provider workflow changes require their atomic transition'; END IF;
 END IF;
 IF NEW.provider_review_blocked AND NEW.active_review_snapshot_id IS NOT NULL THEN RAISE EXCEPTION 'unavailable provider cannot activate review'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER zz_proposal_provider_workflow_guard BEFORE INSERT OR UPDATE ON proposals FOR EACH ROW EXECUTE FUNCTION proposal_provider_workflow_guard();
CREATE FUNCTION provider_workflow_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM proposals p JOIN proposal_pr_poll q ON q.proposal_id=p.id
  JOIN proposal_pr_observations v ON v.id=NEW.observation_id JOIN repositories r ON r.id=p.repository_id
  JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id
  JOIN audit_events a ON a.id=NEW.audit_id JOIN outbox e ON e.id=NEW.event_id
  WHERE p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id AND p.repository_id=NEW.repository_id
   AND p.last_provider_transition_id=NEW.id AND provider_workflow_frame(p)=NEW.after_frame
   AND q.worker IS NULL AND q.reason='OBSERVED' AND q.last_observation=v.id AND q.scope=v.scope AND q.fingerprint=v.fingerprint
   AND q.wake_version=r.ref_wake_version AND q.observed_refresh_version=q.refresh_version
   AND NOT EXISTS(SELECT 1 FROM proposal_ref_refresh f WHERE f.proposal_id=p.id AND f.generation>q.observed_refresh_version)
   AND v.organization_id=p.organization_id AND v.proposal_id=p.id AND v.repository_id=p.repository_id
   AND (v.scope->>'proposal_version')::bigint=(NEW.before_frame->>'version')::bigint
   AND v.scope->>'proposal_state'=NEW.before_frame->>'state'
   AND (v.scope->>'repository_version')::bigint=r.ref_configuration_version
   AND v.scope->>'binding_operation'=b.created_operation::text
   AND a.organization_id=NEW.organization_id AND a.actor_id IS NULL AND a.operation_id IS NULL AND a.action='PROVIDER_WORKFLOW_APPLIED'
   AND a.entity_id=NEW.proposal_id AND a.before_ref=NEW.before_frame->>'head_sha' AND a.after_ref=NEW.after_frame->>'head_sha' AND a.result=NEW.kind
   AND e.organization_id=NEW.organization_id AND e.event_type='PROVIDER_WORKFLOW_APPLIED' AND e.entity_id=NEW.proposal_id
   AND e.payload=jsonb_build_object('transition_id',NEW.id,'observation_id',NEW.observation_id,'kind',NEW.kind,
    'from_state',NEW.before_frame->>'state','to_state',NEW.after_frame->>'state','prior_version',NEW.before_frame->'version',
    'applied_version',NEW.after_frame->'version','origin','GITHUB_EXTERNAL')) THEN RAISE EXCEPTION 'provider workflow requires its exact proposal, audit and event'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER provider_workflow_complete AFTER INSERT ON provider_workflow_transitions DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION provider_workflow_complete();
CREATE TRIGGER provider_workflow_immutable BEFORE UPDATE OR DELETE ON provider_workflow_transitions FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER provider_workflow_no_truncate BEFORE TRUNCATE ON provider_workflow_transitions FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE INDEX provider_workflow_history ON provider_workflow_transitions(organization_id,proposal_id,created_at,id);
CREATE OR REPLACE FUNCTION ref_sync_event_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM proposal_ref_refresh WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM proposal_ref_observations WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM github_webhook_targets WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM proposal_pr_observations WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM provider_workflow_transitions WHERE event_id=OLD.id) THEN
  IF TG_OP='DELETE' THEN RAISE EXCEPTION 'ref event is durable'; END IF;
  IF ROW(NEW.id,NEW.organization_id,NEW.event_type,NEW.entity_id,NEW.payload,NEW.created_at)
    IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.event_type,OLD.entity_id,OLD.payload,OLD.created_at)
    OR (OLD.sent_at IS NOT NULL AND NEW.sent_at IS DISTINCT FROM OLD.sent_at) THEN RAISE EXCEPTION 'ref event scope is immutable'; END IF;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
END $$;
