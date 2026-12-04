-- Merge jobs are enqueued atomically with their reservation. The reservation
-- audit/outbox event is independently deliverable and must not gate the
-- provider worker on an unrelated outbox consumer.
CREATE OR REPLACE FUNCTION merge_journal_complete() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op uuid; valid boolean;
BEGIN
  IF TG_TABLE_NAME='jobs' THEN
    IF NEW.kind<>'MERGE_PROPOSAL' THEN RETURN NULL; END IF; op:=NEW.operation_id;
  ELSIF TG_TABLE_NAME='git_operations' THEN
    IF NEW.kind<>'MERGE' THEN RETURN NULL; END IF; op:=NEW.id;
  ELSIF TG_TABLE_NAME='merge_intents' THEN op:=NEW.operation_id;
  ELSE op:=NEW.operation_id; END IF;
  SELECT EXISTS(
    SELECT 1 FROM merge_intents i JOIN jobs j ON j.id=i.job_id AND j.operation_id=i.operation_id
      JOIN git_operations o ON o.id=i.operation_id AND o.organization_id=i.organization_id
      JOIN outbox e ON e.id=i.event_id LEFT JOIN merge_writes w ON w.operation_id=i.operation_id
      JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id
      JOIN repositories r ON r.id=i.repository_id AND r.organization_id=i.organization_id
      LEFT JOIN merge_results x ON x.operation_id=i.operation_id
    WHERE i.operation_id=op AND i.organization_id=o.organization_id AND i.proposal_id=o.proposal_id
      AND i.actor_id=o.actor_id AND i.request_hash=o.request_hash AND i.expected_head=o.expected_sha
      AND j.kind='MERGE_PROPOSAL' AND j.organization_id=i.organization_id AND o.kind='MERGE'
      AND e.organization_id=i.organization_id AND e.entity_id=i.proposal_id AND e.event_type='MERGE_RESERVED'
      AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=i.audit_id AND a.organization_id=i.organization_id
        AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
        AND a.action='MERGE_RESERVED' AND a.after_ref=i.snapshot_id::text)
      AND ((x.operation_id IS NULL AND o.state IN ('PENDING','RUNNING','UNKNOWN','FAILED')
        AND j.state IN ('QUEUED','RUNNING','FAILED') AND (o.state<>'FAILED' OR j.state='FAILED')
        AND ((w.operation_id IS NULL AND o.state IN ('PENDING','FAILED'))
          OR (w.operation_id IS NOT NULL AND o.state IN ('RUNNING','UNKNOWN')))
        AND ((o.state IN ('PENDING','RUNNING','UNKNOWN') AND EXISTS(SELECT 1 FROM merge_repository_locks l
            WHERE l.operation_id=i.operation_id AND l.repository_id=i.repository_id))
          OR (o.state='FAILED' AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=i.operation_id)))
        AND ((o.state IN ('PENDING','RUNNING','UNKNOWN') AND p.state='MERGING'
            AND p.active_review_snapshot_id=i.snapshot_id)
          OR (o.state='FAILED' AND p.state='IN_REVIEW' AND p.active_review_snapshot_id IS NULL))
       OR (x.operation_id IS NOT NULL AND o.state=CASE WHEN x.disposition='MERGED' THEN 'SUCCEEDED' ELSE 'FAILED' END
        AND j.state=CASE WHEN x.disposition='MERGED' THEN 'SUCCEEDED' ELSE 'FAILED' END
        AND j.result=jsonb_build_object('phase',x.disposition,'merge_commit_sha',x.merge_commit_sha)
        AND EXISTS(SELECT 1 FROM audit_events a WHERE a.id=x.audit_id AND a.organization_id=i.organization_id
          AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
          AND a.action='MERGE_RESOLVED' AND a.result=x.disposition)
        AND EXISTS(SELECT 1 FROM outbox z WHERE z.id=x.event_id AND z.organization_id=i.organization_id
          AND z.event_type='MERGE_RESOLVED' AND z.entity_id=i.proposal_id
          AND z.payload=jsonb_build_object('operation_id',i.operation_id,'disposition',x.disposition,
            'merge_commit_sha',x.merge_commit_sha,'observed_main_sha',x.observed_main_sha))
        AND ((x.disposition='MERGED' AND p.state='MERGED' AND p.target_sha=x.observed_main_sha
            AND p.active_review_snapshot_id IS NULL AND r.current_main_sha=x.observed_main_sha)
          OR (x.disposition<>'MERGED' AND p.state='IN_REVIEW' AND p.active_review_snapshot_id IS NULL))
        AND NOT EXISTS(SELECT 1 FROM merge_repository_locks l WHERE l.operation_id=i.operation_id))
      AND (x.operation_id IS NULL OR EXISTS(SELECT 1 FROM audit_events a WHERE a.organization_id=i.organization_id
        AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
        AND a.action='MERGE_RESOLVED' AND a.result=x.disposition AND a.after_ref=CASE WHEN x.disposition='MERGED' THEN x.observed_main_sha ELSE NULL END))
      AND (x.operation_id IS NULL OR x.disposition='MERGED' OR NOT EXISTS(SELECT 1 FROM merge_writes w WHERE w.operation_id=i.operation_id))
      AND (w.operation_id IS NULL OR EXISTS(SELECT 1 FROM audit_events a WHERE a.organization_id=i.organization_id
        AND a.actor_id=i.actor_id AND a.operation_id=i.operation_id AND a.entity_id=i.proposal_id
        AND a.action='MERGE_WRITE_STARTED' AND a.after_ref=i.expected_head)))
  )) INTO valid;
  IF NOT valid THEN RAISE EXCEPTION 'merge journal requires its exact durable reservation and reconciliation'; END IF;
  RETURN NULL;
END $$;
