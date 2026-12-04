-- A pre-write ref change is a terminal superseded result, not evidence that a
-- provider mutation started. Permit only those two terminal dispositions to
-- reconcile without a write marker.
CREATE OR REPLACE FUNCTION proposal_base_update_result_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(
    SELECT 1 FROM proposal_base_update_intents i
      LEFT JOIN proposal_base_update_writes w ON w.operation_id=i.operation_id
      JOIN jobs j ON j.id=i.job_id JOIN git_operations o ON o.id=i.operation_id
    WHERE i.operation_id=NEW.operation_id AND i.request_hash=NEW.request_hash
      AND j.kind='UPDATE_PROPOSAL_BASE' AND j.state='RUNNING'
      AND j.lease_owner=NEW.fence_worker AND j.attempts=NEW.fence_attempt
      AND j.leased_until>clock_timestamp() AND o.kind='REFRESH_BASE'
      AND ((w.operation_id IS NOT NULL AND o.state IN ('RUNNING','UNKNOWN'))
        OR (w.operation_id IS NULL AND o.state='PENDING'
          AND NEW.disposition IN ('SUPERSEDED','NOT_UPDATED')))
    FOR SHARE OF i,j,o
  ) THEN RAISE EXCEPTION 'base update result requires its live worker fence and matching write phase'; END IF;
  RETURN NEW;
END $$;
