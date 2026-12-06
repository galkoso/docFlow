-- Snapshot publication activates the prepared review as IN_REVIEW. Permit
-- that state transition only when the sealed snapshot and activated
-- submission result were committed together by the submission worker.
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
  ELSIF NEW.last_provider_transition_id IS DISTINCT FROM OLD.last_provider_transition_id
    AND EXISTS(
      SELECT 1 FROM provider_workflow_transitions t
      WHERE t.id=NEW.last_provider_transition_id AND t.organization_id=NEW.organization_id
        AND t.proposal_id=NEW.id AND t.repository_id=NEW.repository_id
        AND t.created_transaction=txid_current()
        AND t.before_frame=provider_workflow_frame(OLD)
        AND t.after_frame=provider_workflow_frame(NEW)
    ) THEN
    RETURN NEW;
  ELSIF NEW.state='IN_REVIEW' AND OLD.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
    AND NEW.version=OLD.version+1
    AND EXISTS(
      SELECT 1 FROM review_submission_results x
      JOIN review_snapshots s ON s.id=x.snapshot_id AND s.organization_id=x.organization_id
        AND s.proposal_id=x.proposal_id
      JOIN review_submissions q ON q.operation_id=x.operation_id
        AND q.organization_id=x.organization_id
      WHERE x.organization_id=OLD.organization_id AND x.proposal_id=OLD.id
        AND x.snapshot_id=NEW.active_review_snapshot_id AND x.activated
        AND x.applied_version=NEW.version AND x.created_transaction=txid_current()
        AND s.state='READY' AND s.created_transaction=txid_current()
        AND s.repository_id=OLD.repository_id AND s.head_sha=NEW.head_sha
        AND s.target_sha=NEW.target_sha AND s.recorded_base_sha=NEW.base_sha
        AND q.proposal_id=OLD.id AND q.repository_id=OLD.repository_id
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
