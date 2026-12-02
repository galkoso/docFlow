CREATE TABLE proposal_pr_poll (
 proposal_id uuid PRIMARY KEY,
 organization_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 scope jsonb NOT NULL CHECK(jsonb_typeof(scope)='object' AND octet_length(scope::text)<=4096),
 worker uuid,
 attempt integer NOT NULL CHECK(attempt>0),
 leased_until timestamptz,
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 wake_version bigint NOT NULL CHECK(wake_version>=0),
 refresh_version bigint NOT NULL CHECK(refresh_version>=0),
 observed_refresh_version bigint NOT NULL DEFAULT 0 CHECK(observed_refresh_version>=0 AND observed_refresh_version<=refresh_version),
 fingerprint text CHECK(fingerprint~'^[a-f0-9]{64}$'),
 last_observation uuid,
 checked_at timestamptz,
 reason text NOT NULL DEFAULT 'CLAIMED' CHECK(reason IN ('CLAIMED','OBSERVED','SUPERSEDED','MOVING','PROVIDER_UNAVAILABLE','RATE_LIMITED','CONFIGURATION_CHANGED','TIMED_OUT')),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id),
 CHECK((worker IS NULL)=(leased_until IS NULL))
);
CREATE FUNCTION pr_lifecycle_scope(o uuid,pid uuid,rid uuid) RETURNS jsonb LANGUAGE sql STABLE AS $$
 SELECT jsonb_build_object('proposal_version',p.version,'proposal_state',p.state,'repository_version',r.ref_configuration_version,
  'binding_operation',b.created_operation,'remote_id',b.remote_id,'installation_id',b.installation_id,
  'branch',b.branch,'pr_number',b.pr_number,'provider_id',b.provider_id,'node_id',b.node_id)
 FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
 JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id AND b.repository_id=p.repository_id AND b.branch=p.branch
 WHERE p.id=pid AND p.organization_id=o AND p.repository_id=rid AND p.state<>'PROVISIONING'
  AND r.provider='GITHUB' AND r.default_branch='main' AND ltrim(r.remote_id,'0+')=b.remote_id AND ltrim(r.installation_id,'0+')=b.installation_id
$$;
CREATE FUNCTION pr_lifecycle_evidence_valid(v jsonb) RETURNS boolean LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE k text; s text;
BEGIN
 IF jsonb_typeof(v)<>'object' OR octet_length(v::text)>4096 OR v IS DISTINCT FROM jsonb_build_object(
  'state',v->'state','draft',v->'draft','head_sha',v->'head_sha','target_sha',v->'target_sha','merge_commit_sha',v->'merge_commit_sha',
  'main_sha',v->'main_sha','closed_at',v->'closed_at','merged_at',v->'merged_at') THEN RETURN false; END IF;
 s:=v->>'state'; IF s IS NULL OR s NOT IN ('OPEN','CLOSED','MERGED','MERGE_UNCONFIRMED','MISSING') THEN RETURN false; END IF;
 FOREACH k IN ARRAY ARRAY['head_sha','target_sha','merge_commit_sha','main_sha'] LOOP
  IF v->k<>'null'::jsonb AND (jsonb_typeof(v->k)<>'string' OR NOT(v->>k~'^[a-f0-9]{40,128}$') OR length(v->>k)%2<>0) THEN RETURN false; END IF;
 END LOOP;
 FOREACH k IN ARRAY ARRAY['closed_at','merged_at'] LOOP
  IF v->k<>'null'::jsonb THEN
   IF jsonb_typeof(v->k)<>'string' OR length(v->>k)>64 OR NOT(v->>k~'^[0-9]{4}-.*(Z|[+-][0-9]{2}:[0-9]{2})$') THEN RETURN false; END IF;
   PERFORM (v->>k)::timestamptz;
  END IF;
 END LOOP;
 IF s='MISSING' THEN RETURN v->>'draft' IS NULL AND v->>'head_sha' IS NULL AND v->>'target_sha' IS NULL AND v->>'merge_commit_sha' IS NULL AND v->>'main_sha' IS NULL AND v->>'closed_at' IS NULL AND v->>'merged_at' IS NULL; END IF;
 IF jsonb_typeof(v->'draft')<>'boolean' THEN RETURN false; END IF;
 IF v->>'head_sha' IS NULL OR v->>'target_sha' IS NULL THEN RETURN false; END IF;
 IF s='OPEN' THEN RETURN v->>'merge_commit_sha' IS NULL AND v->>'main_sha' IS NULL AND v->>'closed_at' IS NULL AND v->>'merged_at' IS NULL; END IF;
 IF v->>'closed_at' IS NULL THEN RETURN false; END IF;
 IF s='CLOSED' THEN RETURN v->>'merge_commit_sha' IS NULL AND v->>'main_sha' IS NULL AND v->>'merged_at' IS NULL; END IF;
 RETURN v->>'merge_commit_sha' IS NOT NULL AND v->>'main_sha' IS NOT NULL AND v->>'merged_at' IS NOT NULL;
EXCEPTION WHEN OTHERS THEN RETURN false;
END $$;
CREATE TABLE proposal_pr_observations (
 id uuid PRIMARY KEY,
 organization_id uuid NOT NULL,
 proposal_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 scope jsonb NOT NULL,
 worker uuid NOT NULL,
 attempt integer NOT NULL CHECK(attempt>0),
 evidence jsonb NOT NULL CHECK(pr_lifecycle_evidence_valid(evidence)),
 fingerprint text NOT NULL CHECK(fingerprint~'^[a-f0-9]{64}$'),
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 observed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
ALTER TABLE proposal_pr_poll ADD FOREIGN KEY(last_observation) REFERENCES proposal_pr_observations(id) DEFERRABLE INITIALLY DEFERRED;
CREATE FUNCTION pr_lifecycle_observation_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 PERFORM p.id FROM proposals p JOIN repositories r ON r.id=p.repository_id AND r.organization_id=p.organization_id
  JOIN proposal_pull_requests b ON b.proposal_id=p.id AND b.organization_id=p.organization_id
  WHERE p.id=NEW.proposal_id AND p.organization_id=NEW.organization_id FOR SHARE OF p,r,b;
 IF NOT EXISTS(SELECT 1 FROM proposal_pr_poll q WHERE q.organization_id=NEW.organization_id AND q.proposal_id=NEW.proposal_id AND q.repository_id=NEW.repository_id
  AND q.scope=NEW.scope AND NEW.scope IS NOT DISTINCT FROM pr_lifecycle_scope(NEW.organization_id,NEW.proposal_id,NEW.repository_id)
  AND q.worker=NEW.worker AND q.attempt=NEW.attempt AND q.leased_until>clock_timestamp()) THEN RAISE EXCEPTION 'PR observation requires its current registered scope and live attempt'; END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER pr_lifecycle_observation_guard BEFORE INSERT ON proposal_pr_observations FOR EACH ROW EXECUTE FUNCTION pr_lifecycle_observation_guard();
CREATE FUNCTION pr_lifecycle_observation_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM proposal_pr_poll q JOIN audit_events a ON a.id=NEW.audit_id JOIN outbox e ON e.id=NEW.event_id
  WHERE q.organization_id=NEW.organization_id AND q.proposal_id=NEW.proposal_id AND q.repository_id=NEW.repository_id
   AND q.scope=NEW.scope AND q.scope IS NOT DISTINCT FROM pr_lifecycle_scope(NEW.organization_id,NEW.proposal_id,NEW.repository_id)
   AND q.attempt=NEW.attempt AND q.worker IS NULL AND q.checked_at IS NOT NULL AND q.observed_refresh_version=q.refresh_version AND q.last_observation=NEW.id AND q.fingerprint=NEW.fingerprint AND q.reason='OBSERVED'
   AND a.organization_id=NEW.organization_id AND a.actor_id IS NULL AND a.operation_id IS NULL AND a.action='PR_LIFECYCLE_OBSERVED'
   AND a.entity_id=NEW.proposal_id AND a.before_ref IS NULL AND a.after_ref=NEW.id::text AND a.result=NEW.evidence->>'state'
   AND e.organization_id=NEW.organization_id AND e.event_type='PR_LIFECYCLE_OBSERVED' AND e.entity_id=NEW.proposal_id
   AND e.payload=jsonb_build_object('observation_id',NEW.id,'fingerprint',NEW.fingerprint,'state',NEW.evidence->>'state')) THEN RAISE EXCEPTION 'PR observation requires its exact completed poll, audit and event'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER pr_lifecycle_observation_complete AFTER INSERT ON proposal_pr_observations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pr_lifecycle_observation_complete();
CREATE TRIGGER pr_lifecycle_observation_immutable BEFORE UPDATE OR DELETE ON proposal_pr_observations FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER pr_lifecycle_observation_no_truncate BEFORE TRUNCATE ON proposal_pr_observations FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE INDEX proposal_pr_poll_due ON proposal_pr_poll(next_at,proposal_id);
CREATE INDEX proposal_pr_observation_history ON proposal_pr_observations(organization_id,proposal_id,observed_at,id);
CREATE OR REPLACE FUNCTION ref_sync_event_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF EXISTS(SELECT 1 FROM proposal_ref_refresh WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM proposal_ref_observations WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM github_webhook_targets WHERE event_id=OLD.id)
  OR EXISTS(SELECT 1 FROM proposal_pr_observations WHERE event_id=OLD.id) THEN
  IF TG_OP='DELETE' THEN RAISE EXCEPTION 'ref event is durable'; END IF;
  IF ROW(NEW.id,NEW.organization_id,NEW.event_type,NEW.entity_id,NEW.payload,NEW.created_at)
    IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.event_type,OLD.entity_id,OLD.payload,OLD.created_at)
    OR (OLD.sent_at IS NOT NULL AND NEW.sent_at IS DISTINCT FROM OLD.sent_at) THEN RAISE EXCEPTION 'ref event scope is immutable'; END IF;
 END IF;
 IF TG_OP='DELETE' THEN RETURN OLD; END IF; RETURN NEW;
END $$;
