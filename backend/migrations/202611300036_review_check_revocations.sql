-- Durable, failure-only system revocation. A proof and its negative journal
-- admission commit together; no human identity is invented or inherited.
ALTER TABLE git_operations ALTER COLUMN actor_id DROP NOT NULL;
ALTER TABLE git_operations ADD CONSTRAINT git_operation_system_actor CHECK(actor_id IS NOT NULL OR kind='REVIEW_CHECK');
CREATE TABLE review_check_revocations (
 id uuid PRIMARY KEY REFERENCES git_operations(id) DEFERRABLE INITIALLY DEFERRED,
 organization_id uuid NOT NULL REFERENCES organizations(id),
 proposal_id uuid NOT NULL,
 target_operation uuid NOT NULL UNIQUE REFERENCES review_check_intents(operation_id),
 target_run_id bigint NOT NULL,
 source_request_hash text NOT NULL CHECK(source_request_hash~'^[a-f0-9]{64}$'),
 reason text NOT NULL CHECK(reason IN ('HEAD_CHANGED','TARGET_CHANGED','POLICY_CHANGED','AUTHORITY_CHANGED','SNAPSHOT_CHANGED','BLOCKERS_CHANGED')),
 basis jsonb NOT NULL CHECK(jsonb_typeof(basis)='object' AND octet_length(basis::text)<=8192),
 authority_digest text NOT NULL CHECK(authority_digest~'^[a-f0-9]{64}$'),
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 created_transaction bigint NOT NULL DEFAULT txid_current(),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(target_operation,target_run_id) REFERENCES review_check_runs(operation_id,run_id),
 CHECK(id<>target_operation)
);
ALTER TABLE review_check_intents ALTER COLUMN actor_id DROP NOT NULL;
ALTER TABLE review_check_intents ADD COLUMN revocation_id uuid UNIQUE REFERENCES review_check_revocations(id) DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE review_check_intents ADD CONSTRAINT review_check_publisher CHECK(
 (actor_id IS NOT NULL AND revocation_id IS NULL) OR
 (actor_id IS NULL AND revocation_id IS NOT NULL AND revocation_id=operation_id AND purpose='INVALIDATION' AND result='FAILURE' AND source_event IS NULL));

-- This function derives reasons from current local facts, never an event flag.
-- Provider-only ref drift needs a separately verified observation workflow.
CREATE FUNCTION review_check_revocation_basis(target uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
 WITH facts AS (
 SELECT i.request_hash,p.version,p.head_sha,p.target_sha,p.review_configuration_version,p.active_review_snapshot_id,p.state,g.policy_version,
 i.proposal_version AS original_version,i.policy_version AS original_policy,i.head_sha AS original_head,i.target_sha AS original_target,i.snapshot_id AS original_snapshot,i.configuration_version AS original_configuration,
 EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=i.organization_id AND m.user_id=i.actor_id
   AND u.status='ACTIVE' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN')) AS publisher_eligible,
 (SELECT count(*) FROM jsonb_array_elements(h.metadata->'assignments') a WHERE NOT EXISTS(
   SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.organization_id=i.organization_id AND m.user_id::text=a->>'reviewer_id'
     AND u.status='ACTIVE' AND m.role IN ('REVIEWER','MAINTAINER','ADMIN') AND a->>'domain'=ANY(m.review_domains))) AS ineligible_assignments,
 (SELECT count(*) FROM official_review_effective x JOIN official_reviews d ON d.id=x.review_id
   WHERE x.organization_id=i.organization_id AND x.proposal_id=i.proposal_id AND x.snapshot_id=i.snapshot_id AND d.decision='REQUEST_CHANGES') AS open_change_requests,
 (SELECT count(*) FROM discussion_threads t LEFT JOIN LATERAL (
   SELECT blocking,resolved FROM discussion_revisions d WHERE d.organization_id=t.organization_id AND d.proposal_id=t.proposal_id AND d.thread_id=t.id ORDER BY version DESC LIMIT 1) d ON true
   WHERE t.organization_id=i.organization_id AND t.proposal_id=i.proposal_id AND (d.blocking IS NULL OR (d.blocking AND NOT d.resolved))) AS open_threads,
 (SELECT count(*) FROM product_questions q LEFT JOIN LATERAL (
   SELECT blocking,state FROM product_question_revisions d WHERE d.organization_id=q.organization_id AND d.proposal_id=q.proposal_id AND d.question_id=q.id ORDER BY version DESC LIMIT 1) d ON true
   WHERE q.organization_id=i.organization_id AND q.proposal_id=i.proposal_id AND (d.blocking IS NULL OR (d.blocking AND d.state<>'DECIDED'))) AS open_questions
 FROM review_check_intents i JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id
 JOIN organizations g ON g.id=p.organization_id JOIN review_snapshots h ON h.id=i.snapshot_id AND h.organization_id=i.organization_id AND h.proposal_id=i.proposal_id
 WHERE i.operation_id=target AND i.purpose='EVALUATION' AND i.actor_id IS NOT NULL
 ), current_source AS (
 SELECT *, CASE
 WHEN policy_version<>original_policy THEN 'POLICY_CHANGED'
 WHEN head_sha<>original_head THEN 'HEAD_CHANGED'
 WHEN target_sha<>original_target THEN 'TARGET_CHANGED'
 WHEN version<>original_version OR active_review_snapshot_id IS DISTINCT FROM original_snapshot OR review_configuration_version<>original_configuration
   OR state NOT IN ('IN_REVIEW','CHANGES_REQUESTED','APPROVED') THEN 'SNAPSHOT_CHANGED'
 WHEN NOT publisher_eligible OR ineligible_assignments>0 THEN 'AUTHORITY_CHANGED'
 WHEN open_change_requests>0 OR open_threads>0 OR open_questions>0 THEN 'BLOCKERS_CHANGED'
 ELSE NULL END AS reason FROM facts
 )
 SELECT jsonb_build_object('reason',reason,'source_request_hash',request_hash,'proposal_version',version,'head_sha',head_sha,'target_sha',target_sha,
 'configuration_version',review_configuration_version,'snapshot_id',active_review_snapshot_id,'state',state,'policy_version',policy_version,
 'publisher_eligible',publisher_eligible,'ineligible_assignments',ineligible_assignments,'open_change_requests',open_change_requests,'open_threads',open_threads,'open_questions',open_questions)
 FROM current_source WHERE reason IS NOT NULL
$$;
CREATE FUNCTION review_check_revocation_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.created_transaction<>txid_current() OR NEW.basis IS DISTINCT FROM review_check_revocation_basis(NEW.target_operation)
   OR NEW.reason IS DISTINCT FROM NEW.basis->>'reason' OR NOT EXISTS(
   SELECT 1 FROM review_check_intents t JOIN review_check_runs b ON b.operation_id=t.operation_id
   WHERE t.operation_id=NEW.target_operation AND t.organization_id=NEW.organization_id AND t.proposal_id=NEW.proposal_id AND t.purpose='EVALUATION'
     AND t.request_hash=NEW.source_request_hash AND b.run_id=NEW.target_run_id FOR SHARE OF t,b)
 THEN RAISE EXCEPTION 'system revocation requires exact recorded run and proven current negative facts'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER review_check_revocation_insert BEFORE INSERT ON review_check_revocations FOR EACH ROW EXECUTE FUNCTION review_check_revocation_insert();
CREATE TRIGGER review_check_revocation_immutable BEFORE UPDATE OR DELETE ON review_check_revocations FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER review_check_revocation_no_truncate BEFORE TRUNCATE ON review_check_revocations FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE FUNCTION review_check_system_scope(op uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM review_check_intents i JOIN review_check_revocations v ON v.id=i.revocation_id
 JOIN review_check_intents t ON t.operation_id=v.target_operation
 WHERE i.operation_id=op AND i.actor_id IS NULL AND i.revocation_id=i.operation_id AND i.purpose='INVALIDATION' AND i.result='FAILURE'
   AND i.target_operation=v.target_operation AND i.target_run_id=v.target_run_id AND i.invalidation_reason=v.reason
   AND i.organization_id=v.organization_id AND i.proposal_id=v.proposal_id AND v.source_request_hash=t.request_hash AND i.authority_digest=v.authority_digest
   AND ROW(i.organization_id,i.proposal_id,i.repository_id,i.snapshot_id,i.remote_id,i.installation_id,i.app_id,i.branch,i.head_sha,i.target_sha,i.merge_base_sha,
     i.proposal_version,i.configuration_version,i.policy_version,i.fingerprint,i.evidence_digest)
     IS NOT DISTINCT FROM ROW(t.organization_id,t.proposal_id,t.repository_id,t.snapshot_id,t.remote_id,t.installation_id,t.app_id,t.branch,t.head_sha,t.target_sha,t.merge_base_sha,
     t.proposal_version,t.configuration_version,t.policy_version,t.fingerprint,t.evidence_digest))
$$;

CREATE OR REPLACE FUNCTION review_check_intent_insert() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.revocation_id IS NOT NULL THEN
   IF NEW.created_transaction<>txid_current() OR NEW.actor_id IS NOT NULL OR NEW.purpose<>'INVALIDATION' OR NEW.result<>'FAILURE'
     OR NOT EXISTS(SELECT 1 FROM review_check_revocations v JOIN review_check_intents t ON t.operation_id=v.target_operation
       JOIN git_operations o ON o.id=NEW.operation_id JOIN jobs j ON j.id=NEW.job_id
       JOIN proposals p ON p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id
       JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
       WHERE v.id=NEW.revocation_id AND v.id=NEW.operation_id AND v.organization_id=NEW.organization_id AND v.proposal_id=NEW.proposal_id
       AND v.target_operation=NEW.target_operation AND v.target_run_id=NEW.target_run_id AND v.reason=NEW.invalidation_reason AND v.authority_digest=NEW.authority_digest
       AND v.source_request_hash=t.request_hash
       AND ROW(NEW.repository_id,NEW.snapshot_id,NEW.remote_id,NEW.installation_id,NEW.app_id,NEW.branch,NEW.head_sha,NEW.target_sha,NEW.merge_base_sha,
         NEW.proposal_version,NEW.configuration_version,NEW.policy_version,NEW.fingerprint,NEW.evidence_digest)
         IS NOT DISTINCT FROM ROW(t.repository_id,t.snapshot_id,t.remote_id,t.installation_id,t.app_id,t.branch,t.head_sha,t.target_sha,t.merge_base_sha,
         t.proposal_version,t.configuration_version,t.policy_version,t.fingerprint,t.evidence_digest)
       AND o.organization_id=NEW.organization_id AND o.proposal_id=NEW.proposal_id AND o.actor_id IS NULL AND o.kind='REVIEW_CHECK' AND o.state='PENDING'
       AND o.idempotency_key=NEW.operation_id::text AND o.request_hash=NEW.request_hash AND o.expected_sha=NEW.head_sha
       AND j.operation_id=o.id AND j.organization_id=o.organization_id AND j.kind='PUBLISH_REVIEW_CHECK' AND j.state='QUEUED' AND j.attempts=0
       AND j.max_attempts BETWEEN 1 AND 32 AND j.payload=jsonb_build_object('operation_id',o.id)
       AND p.repository_id=NEW.repository_id AND p.branch=NEW.branch AND r.provider='GITHUB' AND r.default_branch='main'
       AND r.check_app_id=NEW.app_id AND ltrim(r.remote_id,'0+')=NEW.remote_id::text AND ltrim(r.installation_id,'0+')=NEW.installation_id::text
       FOR SHARE OF v,t,o,j,p,r) THEN RAISE EXCEPTION 'system check intent requires its exact revocation proof and current binding'; END IF;
   RETURN NEW;
 END IF;
 IF NEW.created_transaction<>txid_current() OR NOT EXISTS(SELECT 1 FROM git_operations o
  JOIN jobs j ON j.operation_id=o.id AND j.organization_id=o.organization_id
  JOIN proposals p ON p.id=o.proposal_id AND p.organization_id=o.organization_id
  JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
  JOIN organizations g ON g.id=p.organization_id
  JOIN review_snapshots h ON h.id=NEW.snapshot_id AND h.organization_id=p.organization_id AND h.proposal_id=p.id
  JOIN memberships m ON m.organization_id=p.organization_id AND m.user_id=NEW.actor_id
  JOIN users u ON u.id=m.user_id
  WHERE o.id=NEW.operation_id AND o.organization_id=NEW.organization_id AND o.proposal_id=NEW.proposal_id AND o.actor_id=NEW.actor_id
    AND o.kind='REVIEW_CHECK' AND o.state='PENDING' AND o.idempotency_key=NEW.operation_id::text
    AND o.request_hash=NEW.request_hash AND o.expected_sha=NEW.head_sha
    AND j.id=NEW.job_id AND j.kind='PUBLISH_REVIEW_CHECK' AND j.state='QUEUED' AND j.attempts=0
    AND j.payload=jsonb_build_object('operation_id',NEW.operation_id) AND j.max_attempts BETWEEN 1 AND 32
    AND p.repository_id=NEW.repository_id AND p.branch=NEW.branch AND r.provider='GITHUB' AND r.default_branch='main'
    AND r.check_app_id=NEW.app_id AND ltrim(r.remote_id,'0+')=NEW.remote_id::text AND ltrim(r.installation_id,'0+')=NEW.installation_id::text
    AND h.state='READY' AND h.repository_id=NEW.repository_id AND h.branch=NEW.branch AND h.head_sha=NEW.head_sha
    AND h.target_sha=NEW.target_sha AND h.merge_base_sha=NEW.merge_base_sha AND h.fingerprint=NEW.fingerprint
    AND h.evidence_digest=NEW.evidence_digest AND h.configuration_version=NEW.configuration_version AND h.policy_version=NEW.policy_version
    AND ltrim(h.remote_id,'0+')=NEW.remote_id::text AND ltrim(h.installation_id,'0+')=NEW.installation_id::text
    AND u.status='ACTIVE' AND ((NEW.purpose='EVALUATION' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN')
      AND p.version=NEW.proposal_version AND pr_sync_snapshot_current(NEW.organization_id,NEW.proposal_id,NEW.snapshot_id)
      AND g.policy_version=NEW.policy_version AND p.state IN ('IN_REVIEW','CHANGES_REQUESTED','APPROVED'))
     OR (NEW.purpose='INVALIDATION' AND m.role IN ('MAINTAINER','ADMIN') AND EXISTS(SELECT 1 FROM review_check_runs b
       WHERE b.operation_id=NEW.target_operation AND b.run_id=NEW.target_run_id AND b.organization_id=NEW.organization_id
        AND b.proposal_id=NEW.proposal_id AND b.repository_id=NEW.repository_id AND b.remote_id=NEW.remote_id AND b.app_id=NEW.app_id AND b.head_sha=NEW.head_sha)))
    FOR SHARE OF o,j,p,r,g,h,m,u) THEN RAISE EXCEPTION 'check intent requires current scoped authority, snapshot, App and exact queued work'; END IF;
 RETURN NEW;
END $$;
CREATE OR REPLACE FUNCTION review_check_lock_scope(op uuid, current_required boolean) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
 RETURN EXISTS(SELECT 1 FROM review_check_intents i
  JOIN proposals p ON p.id=i.proposal_id AND p.organization_id=i.organization_id
  JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
  JOIN organizations g ON g.id=p.organization_id
  WHERE i.operation_id=op AND p.repository_id=i.repository_id AND p.branch=i.branch
    AND r.provider='GITHUB' AND r.default_branch='main' AND r.check_app_id=i.app_id
    AND ltrim(r.remote_id,'0+')=i.remote_id::text AND ltrim(r.installation_id,'0+')=i.installation_id::text
    AND ((i.revocation_id IS NOT NULL AND review_check_system_scope(i.operation_id)) OR (i.actor_id IS NOT NULL AND (NOT current_required OR (
      EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id
        WHERE m.organization_id=i.organization_id AND m.user_id=i.actor_id AND u.status='ACTIVE'
          AND ((i.purpose='EVALUATION' AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN'))
            OR (i.purpose='INVALIDATION' AND m.role IN ('MAINTAINER','ADMIN'))) FOR SHARE OF m,u)
      AND (i.purpose='INVALIDATION' OR (p.version=i.proposal_version AND p.head_sha=i.head_sha AND p.target_sha=i.target_sha
        AND p.review_configuration_version=i.configuration_version AND g.policy_version=i.policy_version
        AND p.state IN ('IN_REVIEW','CHANGES_REQUESTED','APPROVED')
        AND pr_sync_snapshot_current(i.organization_id,i.proposal_id,i.snapshot_id)))))
  ))
  FOR SHARE OF i,p,r,g);
END $$;
CREATE OR REPLACE FUNCTION review_check_complete() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE op uuid; i review_check_intents; j jobs; o git_operations; x review_check_results;
BEGIN
 IF TG_TABLE_NAME='jobs' THEN IF NEW.kind<>'PUBLISH_REVIEW_CHECK' THEN RETURN NULL; END IF; op:=NEW.operation_id;
 ELSIF TG_TABLE_NAME='git_operations' THEN IF NEW.kind<>'REVIEW_CHECK' THEN RETURN NULL; END IF; op:=NEW.id;
 ELSE op:=NEW.operation_id; END IF;
 SELECT * INTO i FROM review_check_intents WHERE operation_id=op;
 SELECT * INTO j FROM jobs WHERE id=i.job_id;
 SELECT * INTO o FROM git_operations WHERE id=op;
 SELECT * INTO x FROM review_check_results WHERE operation_id=op;
 IF i.operation_id IS NULL OR j.id IS NULL OR o.id IS NULL OR o.kind<>'REVIEW_CHECK' OR j.kind<>'PUBLISH_REVIEW_CHECK'
   OR j.operation_id<>op OR j.organization_id<>i.organization_id OR o.organization_id<>i.organization_id
   OR o.actor_id IS DISTINCT FROM i.actor_id OR o.proposal_id<>i.proposal_id OR o.request_hash<>i.request_hash OR o.expected_sha<>i.head_sha
   OR j.payload<>jsonb_build_object('operation_id',op)
   OR NOT EXISTS(SELECT 1 FROM audit_events a JOIN outbox e ON e.id=i.event_id
      WHERE a.id=i.audit_id AND a.organization_id=i.organization_id AND a.entity_id=i.proposal_id AND a.actor_id IS NOT DISTINCT FROM i.actor_id
       AND a.operation_id=op AND a.action='REVIEW_CHECK_RESERVED' AND a.after_ref=i.snapshot_id::text AND a.result='QUEUED'
       AND e.organization_id=i.organization_id AND e.entity_id=i.proposal_id AND e.event_type='REVIEW_CHECK_QUEUED'
       AND e.payload=jsonb_build_object('operation_id',op,'snapshot_id',i.snapshot_id,'purpose',i.purpose,'result',i.result))
   OR (EXISTS(SELECT 1 FROM review_check_writes WHERE operation_id=op) AND o.state NOT IN ('RUNNING','UNKNOWN','SUCCEEDED'))
   OR (o.state='FAILED' AND j.state NOT IN ('FAILED','CANCELLED'))
   OR (o.state='PENDING' AND j.state NOT IN ('QUEUED','RUNNING'))
   OR (o.state='RUNNING' AND j.state<>'RUNNING')
   OR (j.state IN ('FAILED','CANCELLED') AND
     ((EXISTS(SELECT 1 FROM review_check_writes WHERE operation_id=op) AND (j.state<>'FAILED' OR o.state<>'UNKNOWN'))
       OR (NOT EXISTS(SELECT 1 FROM review_check_writes WHERE operation_id=op) AND o.state<>'FAILED')))
   OR (x.operation_id IS NOT NULL AND (j.state<>'SUCCEEDED' OR o.state<>'SUCCEEDED' OR o.result_sha IS DISTINCT FROM i.head_sha
      OR j.result IS DISTINCT FROM jsonb_build_object('phase','REVIEW_CHECK_PUBLISHED','run_id',x.run_id,'result',x.result)
      OR NOT EXISTS(SELECT 1 FROM audit_events a JOIN outbox e ON e.id=x.event_id
        WHERE a.id=x.audit_id AND a.organization_id=i.organization_id AND a.entity_id=i.proposal_id AND a.actor_id IS NOT DISTINCT FROM i.actor_id
          AND a.operation_id=op AND a.action='REVIEW_CHECK_PUBLISHED' AND a.after_ref=x.run_id::text AND a.result='PUBLISHED'
          AND e.organization_id=i.organization_id AND e.entity_id=i.proposal_id AND e.event_type='REVIEW_CHECK_PUBLISHED'
          AND e.payload=jsonb_build_object('operation_id',op,'snapshot_id',i.snapshot_id,'run_id',x.run_id,'result',x.result))))
   OR ((j.state='SUCCEEDED' OR o.state='SUCCEEDED') AND x.operation_id IS NULL) THEN
   RAISE EXCEPTION 'check journal is incomplete'; END IF;
 RETURN NULL;
END $$;

CREATE FUNCTION review_check_revocation_complete() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE proof uuid; v review_check_revocations;
BEGIN
 IF TG_TABLE_NAME='review_check_intents' THEN proof:=NEW.revocation_id; ELSE proof:=NEW.id; END IF;
 IF proof IS NULL THEN RETURN NULL; END IF;
 SELECT * INTO v FROM review_check_revocations WHERE id=proof;
 IF v.id IS NULL OR NOT review_check_system_scope(v.id) OR NOT EXISTS(
   SELECT 1 FROM audit_events a JOIN outbox e ON e.id=v.event_id WHERE a.id=v.audit_id AND a.actor_id IS NULL
     AND a.organization_id=v.organization_id AND a.entity_id=v.proposal_id AND a.operation_id=v.id
     AND a.action='REVIEW_CHECK_REVOCATION_PROVEN' AND a.after_ref=v.target_operation::text AND a.result=v.reason
     AND e.organization_id=v.organization_id AND e.entity_id=v.proposal_id AND e.event_type='REVIEW_CHECK_REVOCATION_PROVEN'
     AND e.payload=jsonb_build_object('operation_id',v.id,'target_operation',v.target_operation,'reason',v.reason)) THEN
   RAISE EXCEPTION 'revocation proof, system intent and exact audit/event must commit together'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER review_check_revocation_complete AFTER INSERT ON review_check_revocations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION review_check_revocation_complete();
CREATE CONSTRAINT TRIGGER review_check_system_intent_complete AFTER INSERT ON review_check_intents DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION review_check_revocation_complete();
CREATE FUNCTION review_check_revocation_event_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM review_check_revocations WHERE event_id=OLD.id) THEN
   IF TG_OP='DELETE' THEN RAISE EXCEPTION 'revocation event is durable'; END IF;
   IF ROW(NEW.id,NEW.organization_id,NEW.entity_id,NEW.event_type,NEW.payload,NEW.created_at) IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.entity_id,OLD.event_type,OLD.payload,OLD.created_at)
     OR (OLD.sent_at IS NOT NULL AND NEW.sent_at IS DISTINCT FROM OLD.sent_at) THEN RAISE EXCEPTION 'revocation event is immutable'; END IF;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
END $$;
CREATE TRIGGER review_check_revocation_event_guard BEFORE UPDATE OR DELETE ON outbox FOR EACH ROW EXECUTE FUNCTION review_check_revocation_event_guard();
