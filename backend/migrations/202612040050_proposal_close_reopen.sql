-- Site-initiated close/reopen is an auditable lifecycle transition. Reopening
-- requires the exact retained branch head and never restores a prior approval.
CREATE TABLE proposal_lifecycle_actions (
  id uuid PRIMARY KEY,
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  action text NOT NULL CHECK(action IN ('CLOSE','REOPEN')),
  from_state text NOT NULL CHECK(from_state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED','CLOSED')),
  to_state text NOT NULL CHECK(to_state IN ('DRAFT','IN_REVIEW','CLOSED')),
  expected_version bigint NOT NULL CHECK(expected_version>0),
  resulting_version bigint NOT NULL CHECK(resulting_version=expected_version+1),
  head_sha text NOT NULL CHECK(head_sha~'^[a-f0-9]{40,128}$' AND length(head_sha)%2=0),
  reason text NOT NULL CHECK(length(trim(reason)) BETWEEN 1 AND 1000),
  audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
  event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
  created_transaction bigint NOT NULL DEFAULT txid_current(),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  UNIQUE(organization_id,proposal_id,id),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id),
  CHECK((action='CLOSE' AND to_state='CLOSED' AND from_state<>'CLOSED')
     OR (action='REOPEN' AND from_state='CLOSED' AND to_state IN ('DRAFT','IN_REVIEW')))
);

CREATE FUNCTION proposal_lifecycle_action_admit() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE p proposals%ROWTYPE; m memberships%ROWTYPE; latest proposal_lifecycle_actions%ROWTYPE;
        original_state text;
BEGIN
 SELECT * INTO p FROM proposals WHERE organization_id=NEW.organization_id AND id=NEW.proposal_id FOR UPDATE;
 SELECT * INTO m FROM memberships WHERE organization_id=NEW.organization_id AND user_id=NEW.actor_id FOR SHARE;
 IF p.id IS NULL OR m.user_id IS NULL OR m.role NOT IN ('MAINTAINER','ADMIN')
   OR NOT EXISTS(SELECT 1 FROM users WHERE id=NEW.actor_id AND status='ACTIVE')
   OR p.version<>NEW.expected_version OR p.head_sha<>NEW.head_sha
   OR p.state<>NEW.from_state OR p.version=9223372036854775807
   OR EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id AND o.proposal_id=p.id
      AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND o.state IN ('PENDING','RUNNING','UNKNOWN')) THEN
   RAISE EXCEPTION 'proposal lifecycle action requires current maintainer scope';
 END IF;
 IF NEW.action='CLOSE' THEN
   IF p.state NOT IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') OR NEW.to_state<>'CLOSED' THEN
     RAISE EXCEPTION 'proposal cannot be closed from its current state';
   END IF;
 ELSE
   SELECT * INTO latest FROM proposal_lifecycle_actions
    WHERE organization_id=p.organization_id AND proposal_id=p.id ORDER BY created_at DESC,id DESC LIMIT 1;
   IF latest.id IS NOT NULL AND latest.action='CLOSE' AND latest.head_sha=NEW.head_sha THEN
     original_state:=latest.from_state;
   ELSE
     SELECT t.before_frame->>'state' INTO original_state
       FROM provider_workflow_transitions t
       WHERE t.organization_id=p.organization_id AND t.proposal_id=p.id AND t.kind='CLOSED'
         AND t.after_frame->>'state'='CLOSED' AND t.after_frame->>'head_sha'=NEW.head_sha
         AND EXISTS(SELECT 1 FROM provider_workflow_transitions recovered
           WHERE recovered.id=p.last_provider_transition_id AND recovered.kind='RECOVERED'
             AND recovered.created_at>t.created_at)
       ORDER BY t.created_at DESC,t.id DESC LIMIT 1;
   END IF;
   IF p.state<>'CLOSED' OR p.provider_review_blocked OR original_state IS NULL
     OR (original_state<>'DRAFT' AND original_state NOT IN ('IN_REVIEW','CHANGES_REQUESTED','APPROVED'))
     OR NEW.to_state<>(CASE WHEN original_state='DRAFT' THEN 'DRAFT' ELSE 'IN_REVIEW' END) THEN
     RAISE EXCEPTION 'proposal cannot be reopened until its retained branch is available';
   END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER proposal_lifecycle_action_admit BEFORE INSERT ON proposal_lifecycle_actions
  FOR EACH ROW EXECUTE FUNCTION proposal_lifecycle_action_admit();

CREATE FUNCTION proposal_lifecycle_action_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'proposal lifecycle actions are append-only'; END $$;
CREATE TRIGGER proposal_lifecycle_action_immutable BEFORE UPDATE OR DELETE ON proposal_lifecycle_actions
  FOR EACH ROW EXECUTE FUNCTION proposal_lifecycle_action_immutable();
CREATE TRIGGER proposal_lifecycle_action_no_truncate BEFORE TRUNCATE ON proposal_lifecycle_actions
  FOR EACH STATEMENT EXECUTE FUNCTION proposal_lifecycle_action_immutable();

CREATE OR REPLACE FUNCTION merge_proposal_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op merge_intents%ROWTYPE; result merge_results%ROWTYPE;
BEGIN
  IF NEW.state=OLD.state THEN RETURN NEW; END IF;
  IF OLD.state='PROVISIONING' AND NEW.state='DRAFT' THEN
    RETURN NEW;
  ELSIF EXISTS(
    SELECT 1 FROM proposal_lifecycle_actions a WHERE a.organization_id=OLD.organization_id
      AND a.proposal_id=OLD.id AND a.created_transaction=txid_current()
      AND a.from_state=OLD.state AND a.to_state=NEW.state AND a.expected_version=OLD.version
      AND a.resulting_version=NEW.version AND a.head_sha=OLD.head_sha
      AND ROW(NEW.version,NEW.head_sha,NEW.target_sha,NEW.base_sha,NEW.active_review_snapshot_id)
        IS NOT DISTINCT FROM ROW(OLD.version+1,OLD.head_sha,OLD.target_sha,OLD.base_sha,NULL::uuid)
  ) THEN
    RETURN NEW;
  ELSIF OLD.state='APPROVED' AND NEW.state='IN_REVIEW'
    AND NEW.active_review_snapshot_id IS NULL AND NEW.version=OLD.version+1
    AND EXISTS(
      SELECT 1 FROM proposal_base_update_intents i
      JOIN proposal_base_update_results x ON x.operation_id=i.operation_id
      WHERE i.organization_id=OLD.organization_id AND i.proposal_id=OLD.id
        AND i.expected_head=OLD.head_sha AND i.expected_target=OLD.target_sha
        AND x.disposition='UPDATED' AND x.created_transaction=txid_current()
        AND x.new_head_sha=NEW.head_sha AND x.observed_main_sha=NEW.target_sha
        AND i.expected_target=NEW.base_sha
    ) THEN
    RETURN NEW;
  ELSIF NEW.state='MERGING' AND OLD.state='APPROVED' THEN
    SELECT * INTO op FROM merge_intents WHERE proposal_id=OLD.id AND organization_id=OLD.organization_id
      AND snapshot_id=OLD.active_review_snapshot_id ORDER BY created_at DESC LIMIT 1;
    IF op.operation_id IS NULL OR op.created_transaction<>txid_current()
      OR NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=op.operation_id
        AND l.repository_id=OLD.repository_id AND l.organization_id=OLD.organization_id)
      OR ROW(NEW.version,NEW.head_sha,NEW.target_sha,NEW.active_review_snapshot_id)
        IS DISTINCT FROM ROW(OLD.version,OLD.head_sha,OLD.target_sha,OLD.active_review_snapshot_id) THEN
      RAISE EXCEPTION 'MERGING requires its atomic current merge reservation';
    END IF;
  ELSIF OLD.state='MERGING' AND NEW.state IN ('MERGED','APPROVED','IN_REVIEW') THEN
    SELECT * INTO op FROM merge_intents WHERE proposal_id=OLD.id AND organization_id=OLD.organization_id
      AND snapshot_id=OLD.active_review_snapshot_id ORDER BY created_at DESC LIMIT 1;
    SELECT * INTO result FROM merge_results WHERE operation_id=op.operation_id;
    IF op.operation_id IS NULL THEN
      RAISE EXCEPTION 'merge resolution requires its original intent';
    ELSIF result.operation_id IS NULL THEN
      IF NEW.state<>'IN_REVIEW' OR NEW.active_review_snapshot_id IS NOT NULL OR NEW.version<>OLD.version+1
        OR NOT EXISTS(SELECT 1 FROM git_operations o JOIN jobs j ON j.operation_id=o.id
          WHERE o.id=op.operation_id AND o.state='FAILED' AND j.state='FAILED'
            AND NOT EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=o.id)
            AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=o.id)) THEN
        RAISE EXCEPTION 'pre-write merge failure must invalidate the prior approval';
      END IF;
    ELSIF result.created_transaction<>txid_current()
      OR (result.disposition='MERGED' AND (NEW.state<>'MERGED' OR NEW.target_sha<>result.observed_main_sha
        OR NEW.active_review_snapshot_id IS NOT NULL))
      OR (result.disposition<>'MERGED' AND (NEW.state='MERGED' OR NEW.active_review_snapshot_id IS NOT NULL)) THEN
      RAISE EXCEPTION 'merge resolution requires its atomic provider result';
    END IF;
  ELSE
    RAISE EXCEPTION 'proposal merge state transition is invalid';
  END IF;
  RETURN NEW;
END $$;

CREATE FUNCTION proposal_lifecycle_action_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(
   SELECT 1 FROM proposals p JOIN audit_events a ON a.id=NEW.audit_id
     JOIN outbox e ON e.id=NEW.event_id
   WHERE p.organization_id=NEW.organization_id AND p.id=NEW.proposal_id
     AND p.state=NEW.to_state AND p.version=NEW.resulting_version AND p.head_sha=NEW.head_sha
     AND p.active_review_snapshot_id IS NULL
     AND a.organization_id=NEW.organization_id AND a.actor_id=NEW.actor_id
     AND a.action=CASE WHEN NEW.action='CLOSE' THEN 'PROPOSAL_CLOSED' ELSE 'PROPOSAL_REOPENED' END
     AND a.entity_id=NEW.proposal_id
     AND a.before_ref=NEW.from_state AND a.after_ref=NEW.head_sha AND a.result=NEW.reason
     AND e.organization_id=NEW.organization_id AND e.entity_id=NEW.proposal_id
     AND e.event_type='PROPOSAL_LIFECYCLE_CHANGED'
     AND e.payload=jsonb_build_object('action_id',NEW.id,'action',NEW.action,
       'from_state',NEW.from_state,'to_state',NEW.to_state,'version',NEW.resulting_version,
       'head_sha',NEW.head_sha,'reason',NEW.reason)
 ) THEN RAISE EXCEPTION 'proposal lifecycle action requires its exact state, audit and event'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER proposal_lifecycle_action_complete AFTER INSERT ON proposal_lifecycle_actions
  DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION proposal_lifecycle_action_complete();
