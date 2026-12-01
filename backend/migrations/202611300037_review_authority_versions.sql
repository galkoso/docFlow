-- Authority versions survive revoke/restore and membership deletion/rejoining.
-- Only relevant subjects participate in each check's frozen authority vector.
ALTER TABLE users ADD COLUMN review_authority_version bigint NOT NULL DEFAULT 0 CHECK(review_authority_version>=0);
CREATE TABLE review_member_authority (
 organization_id uuid NOT NULL REFERENCES organizations(id),
 user_id uuid NOT NULL REFERENCES users(id),
 version bigint NOT NULL DEFAULT 0 CHECK(version>=0),
 PRIMARY KEY(organization_id,user_id)
);
WITH known AS (
 SELECT organization_id,user_id FROM memberships
 UNION SELECT organization_id,reviewer_id FROM official_reviews
 UNION SELECT organization_id,reviewer_id FROM review_unit_approvals
 UNION SELECT organization_id,actor_id FROM review_check_intents WHERE actor_id IS NOT NULL
 UNION SELECT h.organization_id,CASE WHEN a->>'reviewer_id'~'^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$' THEN (a->>'reviewer_id')::uuid END
 FROM review_snapshots h CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(h.metadata->'assignments')='array' THEN h.metadata->'assignments' ELSE '[]'::jsonb END) a
)
INSERT INTO review_member_authority(organization_id,user_id,version)
 SELECT k.organization_id,k.user_id,CASE WHEN EXISTS(SELECT 1 FROM memberships m WHERE m.organization_id=k.organization_id AND m.user_id=k.user_id) THEN 0 ELSE 1 END
 FROM known k JOIN users u ON u.id=k.user_id;
CREATE FUNCTION review_member_authority_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP IN ('DELETE','TRUNCATE') THEN RAISE EXCEPTION 'review authority history is durable'; END IF;
 IF pg_trigger_depth()<2 OR (TG_OP='INSERT' AND NEW.version<>0)
   OR (TG_OP='UPDATE' AND (ROW(NEW.organization_id,NEW.user_id) IS DISTINCT FROM ROW(OLD.organization_id,OLD.user_id) OR NEW.version<>OLD.version+1)) THEN
   RAISE EXCEPTION 'review authority version requires its membership transition'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER review_member_authority_guard BEFORE INSERT OR UPDATE OR DELETE ON review_member_authority FOR EACH ROW EXECUTE FUNCTION review_member_authority_guard();
CREATE TRIGGER review_member_authority_no_truncate BEFORE TRUNCATE ON review_member_authority FOR EACH STATEMENT EXECUTE FUNCTION review_member_authority_guard();
CREATE FUNCTION review_membership_version() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE prior bigint;
BEGIN
 IF TG_OP='INSERT' THEN
   SELECT version INTO prior FROM review_member_authority WHERE organization_id=NEW.organization_id AND user_id=NEW.user_id FOR UPDATE;
   IF NOT FOUND THEN
     INSERT INTO review_member_authority(organization_id,user_id) VALUES(NEW.organization_id,NEW.user_id) ON CONFLICT DO NOTHING;
   ELSIF NOT EXISTS(SELECT 1 FROM memberships WHERE organization_id=NEW.organization_id AND user_id=NEW.user_id) THEN
     UPDATE review_member_authority SET version=version+1 WHERE organization_id=NEW.organization_id AND user_id=NEW.user_id;
   END IF;
   RETURN NEW;
 END IF;
 IF TG_OP='UPDATE' THEN
   IF ROW(NEW.organization_id,NEW.user_id) IS DISTINCT FROM ROW(OLD.organization_id,OLD.user_id) THEN RAISE EXCEPTION 'membership scope is immutable'; END IF;
   IF NEW.role=OLD.role AND NEW.review_domains IS NOT NULL
     AND ARRAY(SELECT DISTINCT d FROM unnest(NEW.review_domains) d ORDER BY d)=ARRAY(SELECT DISTINCT d FROM unnest(OLD.review_domains) d ORDER BY d) THEN
     NEW.review_domains:=OLD.review_domains;
     RETURN NEW;
   END IF;
 END IF;
 UPDATE review_member_authority SET version=version+1 WHERE organization_id=OLD.organization_id AND user_id=OLD.user_id;
 IF NOT FOUND THEN RAISE EXCEPTION 'membership authority history is unavailable'; END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
END $$;
CREATE TRIGGER review_membership_version BEFORE INSERT OR UPDATE OR DELETE ON memberships FOR EACH ROW EXECUTE FUNCTION review_membership_version();
CREATE FUNCTION review_user_version() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='INSERT' THEN
   IF NEW.review_authority_version<>0 THEN RAISE EXCEPTION 'new user authority starts at zero'; END IF;
 ELSE
   IF NEW.review_authority_version<>OLD.review_authority_version THEN RAISE EXCEPTION 'user authority version is server owned'; END IF;
   IF NEW.status IS DISTINCT FROM OLD.status THEN NEW.review_authority_version:=OLD.review_authority_version+1; END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER review_user_version BEFORE INSERT OR UPDATE ON users FOR EACH ROW EXECUTE FUNCTION review_user_version();

ALTER TABLE official_reviews ADD COLUMN member_version bigint NOT NULL DEFAULT 0 CHECK(member_version>=0);
ALTER TABLE official_reviews ADD COLUMN user_version bigint NOT NULL DEFAULT 0 CHECK(user_version>=0);
ALTER TABLE review_unit_approvals ADD COLUMN member_version bigint NOT NULL DEFAULT 0 CHECK(member_version>=0);
ALTER TABLE review_unit_approvals ADD COLUMN user_version bigint NOT NULL DEFAULT 0 CHECK(user_version>=0);
ALTER TABLE official_review_reads ADD COLUMN member_version bigint NOT NULL DEFAULT 0 CHECK(member_version>=0);
ALTER TABLE official_review_reads ADD COLUMN user_version bigint NOT NULL DEFAULT 0 CHECK(user_version>=0);
CREATE FUNCTION review_approval_authority_stamp() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 SELECT l.version,u.review_authority_version INTO NEW.member_version,NEW.user_version
 FROM memberships m JOIN users u ON u.id=m.user_id JOIN review_member_authority l ON l.organization_id=m.organization_id AND l.user_id=m.user_id
 WHERE m.organization_id=NEW.organization_id AND m.user_id=NEW.reviewer_id FOR SHARE OF m,u;
 IF NOT FOUND THEN RAISE EXCEPTION 'review approval requires current authority history'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER official_review_authority_stamp BEFORE INSERT ON official_reviews FOR EACH ROW EXECUTE FUNCTION review_approval_authority_stamp();
CREATE TRIGGER review_unit_approval_authority_stamp BEFORE INSERT ON review_unit_approvals FOR EACH ROW EXECUTE FUNCTION review_approval_authority_stamp();
CREATE TRIGGER official_review_read_authority_stamp BEFORE INSERT ON official_review_reads FOR EACH ROW EXECUTE FUNCTION review_approval_authority_stamp();
CREATE FUNCTION review_approval_authority_current(org uuid,actor uuid,member_version bigint,user_version bigint) RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM review_member_authority l JOIN users u ON u.id=l.user_id JOIN memberships m ON m.organization_id=l.organization_id AND m.user_id=l.user_id
   WHERE l.organization_id=org AND l.user_id=actor AND l.version=member_version AND u.review_authority_version=user_version)
$$;
CREATE FUNCTION review_check_authority_versions(org uuid,p uuid,h uuid,publisher uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
 WITH subjects AS (
 SELECT publisher AS id WHERE publisher IS NOT NULL
 UNION SELECT CASE WHEN a->>'reviewer_id'~'^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$' THEN (a->>'reviewer_id')::uuid END
 FROM review_snapshots s CROSS JOIN LATERAL jsonb_array_elements(s.metadata->'assignments') a WHERE s.organization_id=org AND s.proposal_id=p AND s.id=h
 )
 SELECT coalesce(jsonb_agg(jsonb_build_array(s.id,coalesce(l.version,0),u.review_authority_version) ORDER BY s.id),'[]'::jsonb)
 FROM subjects s JOIN users u ON u.id=s.id LEFT JOIN review_member_authority l ON l.organization_id=org AND l.user_id=s.id
 WHERE coalesce(l.version,0)>0 OR u.review_authority_version>0
$$;
ALTER TABLE review_check_intents ADD COLUMN authority_versions jsonb NOT NULL DEFAULT '[]'::jsonb
 CHECK(jsonb_typeof(authority_versions)='array' AND jsonb_array_length(authority_versions)<=201 AND octet_length(authority_versions::text)<=32768);

CREATE OR REPLACE FUNCTION review_unit_approval_coverage(org uuid,p uuid,h uuid,actor uuid,area text,fp text)
RETURNS TABLE(available boolean,total_units integer,approved_units integer)
LANGUAGE sql STABLE AS $$
 WITH approved AS (
  SELECT DISTINCT a.unit_id FROM review_unit_approvals a
  WHERE organization_id=org AND proposal_id=p AND snapshot_id=h AND reviewer_id=actor AND domain=area AND fingerprint=fp AND review_approval_authority_current(a.organization_id,a.reviewer_id,a.member_version,a.user_version)
 )
 SELECT s.review_units_version=1 AND s.unit_count>0 AND count(u.unit_id)=s.unit_count,
   s.unit_count,count(a.unit_id)::integer
 FROM review_snapshots s LEFT JOIN review_snapshot_units u ON u.snapshot_id=s.id AND u.organization_id=s.organization_id AND u.proposal_id=s.proposal_id
 LEFT JOIN approved a ON a.unit_id=u.unit_id
 WHERE s.organization_id=org AND s.proposal_id=p AND s.id=h AND s.fingerprint=fp AND s.state='READY'
 GROUP BY s.review_units_version,s.unit_count
$$;
CREATE OR REPLACE FUNCTION review_check_system_scope(op uuid) RETURNS boolean LANGUAGE sql STABLE AS $$
 SELECT EXISTS(SELECT 1 FROM review_check_intents i JOIN review_check_revocations v ON v.id=i.revocation_id
 JOIN review_check_intents t ON t.operation_id=v.target_operation
 WHERE i.operation_id=op AND i.actor_id IS NULL AND i.revocation_id=i.operation_id AND i.purpose='INVALIDATION' AND i.result='FAILURE'
   AND i.target_operation=v.target_operation AND i.target_run_id=v.target_run_id AND i.invalidation_reason=v.reason
   AND i.organization_id=v.organization_id AND i.proposal_id=v.proposal_id AND v.source_request_hash=t.request_hash AND i.authority_digest=v.authority_digest
   AND ROW(i.organization_id,i.proposal_id,i.repository_id,i.snapshot_id,i.remote_id,i.installation_id,i.app_id,i.branch,i.head_sha,i.target_sha,i.merge_base_sha,
     i.proposal_version,i.configuration_version,i.policy_version,i.fingerprint,i.evidence_digest,i.authority_versions)
     IS NOT DISTINCT FROM ROW(t.organization_id,t.proposal_id,t.repository_id,t.snapshot_id,t.remote_id,t.installation_id,t.app_id,t.branch,t.head_sha,t.target_sha,t.merge_base_sha,
     t.proposal_version,t.configuration_version,t.policy_version,t.fingerprint,t.evidence_digest,t.authority_versions))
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
         NEW.proposal_version,NEW.configuration_version,NEW.policy_version,NEW.fingerprint,NEW.evidence_digest,NEW.authority_versions)
         IS NOT DISTINCT FROM ROW(t.repository_id,t.snapshot_id,t.remote_id,t.installation_id,t.app_id,t.branch,t.head_sha,t.target_sha,t.merge_base_sha,
         t.proposal_version,t.configuration_version,t.policy_version,t.fingerprint,t.evidence_digest,t.authority_versions)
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
      AND NEW.authority_versions=review_check_authority_versions(NEW.organization_id,NEW.proposal_id,NEW.snapshot_id,NEW.actor_id) AND p.version=NEW.proposal_version AND pr_sync_snapshot_current(NEW.organization_id,NEW.proposal_id,NEW.snapshot_id)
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
      AND (i.purpose='INVALIDATION' OR (i.authority_versions=review_check_authority_versions(i.organization_id,i.proposal_id,i.snapshot_id,i.actor_id) AND p.version=i.proposal_version AND p.head_sha=i.head_sha AND p.target_sha=i.target_sha
        AND p.review_configuration_version=i.configuration_version AND g.policy_version=i.policy_version
        AND p.state IN ('IN_REVIEW','CHANGES_REQUESTED','APPROVED')
        AND pr_sync_snapshot_current(i.organization_id,i.proposal_id,i.snapshot_id)))))
  ))
  FOR SHARE OF i,p,r,g);
END $$;
CREATE OR REPLACE FUNCTION review_check_revocation_basis(target uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
 WITH facts AS (
 SELECT i.request_hash,p.version,p.head_sha,p.target_sha,p.review_configuration_version,p.active_review_snapshot_id,p.state,g.policy_version,
 i.proposal_version AS original_version,i.policy_version AS original_policy,i.head_sha AS original_head,i.target_sha AS original_target,i.snapshot_id AS original_snapshot,i.configuration_version AS original_configuration,
 i.authority_versions IS DISTINCT FROM review_check_authority_versions(i.organization_id,i.proposal_id,i.snapshot_id,i.actor_id) AS authority_versions_changed,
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
 WHEN authority_versions_changed OR NOT publisher_eligible OR ineligible_assignments>0 THEN 'AUTHORITY_CHANGED'
 WHEN open_change_requests>0 OR open_threads>0 OR open_questions>0 THEN 'BLOCKERS_CHANGED'
 ELSE NULL END AS reason FROM facts
 )
 SELECT jsonb_build_object('reason',reason,'source_request_hash',request_hash,'proposal_version',version,'head_sha',head_sha,'target_sha',target_sha,
 'configuration_version',review_configuration_version,'snapshot_id',active_review_snapshot_id,'state',state,'policy_version',policy_version,
 'authority_versions_changed',authority_versions_changed,'publisher_eligible',publisher_eligible,'ineligible_assignments',ineligible_assignments,'open_change_requests',open_change_requests,'open_threads',open_threads,'open_questions',open_questions)
 FROM current_source WHERE reason IS NOT NULL
$$;
