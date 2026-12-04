-- Base refresh is a durable REFRESH_BASE operation; extend the provider-kind
-- constraint without dropping any established workflow operation kinds.
ALTER TABLE git_operations DROP CONSTRAINT git_operations_kind_check;
ALTER TABLE git_operations ADD CONSTRAINT git_operations_kind_check
  CHECK(kind IN ('CREATE','COMMIT','SUBMIT','EXPORT','IMPORT_APPLY','REFRESH_BASE','MERGE','REVERT','PR_SYNC','REVIEW_CHECK'));

-- Initial provisioning and ordinary closure are proposal lifecycle transitions,
-- while merge transitions continue to require the dedicated merge journal.
CREATE OR REPLACE FUNCTION merge_proposal_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op merge_intents%ROWTYPE; result merge_results%ROWTYPE;
BEGIN
  IF NEW.state=OLD.state THEN RETURN NEW; END IF;
  IF OLD.state='PROVISIONING' AND NEW.state='DRAFT' THEN
    RETURN NEW;
  ELSIF NEW.state='CLOSED' AND OLD.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') THEN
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
