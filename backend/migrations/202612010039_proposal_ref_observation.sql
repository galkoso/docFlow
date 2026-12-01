-- A connection edit/restore must not authorize an earlier in-flight read.
ALTER TABLE repositories ADD COLUMN ref_configuration_version bigint NOT NULL DEFAULT 0 CHECK(ref_configuration_version>=0);
CREATE FUNCTION repository_ref_configuration_version() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF TG_OP='INSERT' THEN
  IF NEW.ref_configuration_version<>0 THEN RAISE EXCEPTION 'repository ref version starts at zero'; END IF;
 ELSE
  IF NEW.ref_configuration_version<>OLD.ref_configuration_version THEN RAISE EXCEPTION 'repository ref version is server owned'; END IF;
  IF ROW(NEW.provider,NEW.remote_id,NEW.installation_id,NEW.default_branch,NEW.check_app_id)
    IS DISTINCT FROM ROW(OLD.provider,OLD.remote_id,OLD.installation_id,OLD.default_branch,OLD.check_app_id) THEN
   NEW.ref_configuration_version:=OLD.ref_configuration_version+1;
  END IF;
 END IF;
 RETURN NEW;
END $$;
CREATE TRIGGER repository_ref_configuration_version BEFORE INSERT OR UPDATE ON repositories FOR EACH ROW EXECUTE FUNCTION repository_ref_configuration_version();

CREATE TABLE proposal_ref_poll (
 proposal_id uuid PRIMARY KEY,
 organization_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 worker uuid,
 attempt integer NOT NULL CHECK(attempt>0),
 leased_until timestamptz,
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 proposal_version bigint NOT NULL,
 repository_version bigint NOT NULL,
 remote_id text NOT NULL,
 installation_id text NOT NULL,
 branch text NOT NULL,
 head_sha text NOT NULL,
 target_sha text NOT NULL,
 ref_state text NOT NULL DEFAULT 'INITIAL' CHECK(ref_state IN ('INITIAL','SYNCED','HEAD_MISSING','TARGET_MISSING','BOTH_MISSING','MOVING','UNCONFIRMED')),
 reason text NOT NULL DEFAULT 'CLAIMED' CHECK(reason IN ('CLAIMED','OBSERVED','SUPERSEDED','PROVIDER_UNAVAILABLE','RATE_LIMITED','CONFIGURATION_CHANGED','TIMED_OUT')),
 checked_at timestamptz,
 last_observation uuid,
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id),
 CHECK((worker IS NULL)=(leased_until IS NULL))
);
CREATE TABLE proposal_ref_observations (
 id uuid PRIMARY KEY,
 organization_id uuid NOT NULL,
 proposal_id uuid NOT NULL,
 repository_id uuid NOT NULL,
 worker uuid NOT NULL,
 attempt integer NOT NULL CHECK(attempt>0),
 prior_version bigint NOT NULL,
 applied_version bigint NOT NULL CHECK(applied_version=prior_version+1),
 repository_version bigint NOT NULL,
 old_head text NOT NULL,
 old_target text NOT NULL,
 new_head text NOT NULL,
 new_target text NOT NULL,
 samples jsonb NOT NULL CHECK(jsonb_typeof(samples)='array' AND jsonb_array_length(samples)=4 AND octet_length(samples::text)<=1024),
 ref_state text NOT NULL CHECK(ref_state IN ('SYNCED','HEAD_MISSING','TARGET_MISSING','BOTH_MISSING','MOVING','UNCONFIRMED')),
 audit_id uuid NOT NULL UNIQUE REFERENCES audit_events(id) DEFERRABLE INITIALLY DEFERRED,
 event_id uuid NOT NULL UNIQUE REFERENCES outbox(id) DEFERRABLE INITIALLY DEFERRED,
 created_transaction bigint NOT NULL DEFAULT txid_current(),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
 FOREIGN KEY(organization_id,repository_id) REFERENCES repositories(organization_id,id)
);
ALTER TABLE proposal_ref_poll ADD FOREIGN KEY(last_observation) REFERENCES proposal_ref_observations(id) DEFERRABLE INITIALLY DEFERRED;
CREATE FUNCTION proposal_ref_observation_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE expected text; h text; t text;
BEGIN
 IF EXISTS(SELECT 1 FROM jsonb_array_elements(NEW.samples) x WHERE x NOT IN ('null'::jsonb,'false'::jsonb) AND (jsonb_typeof(x)<>'string' OR trim(both '"' from x::text)!~'^[a-f0-9]{40,128}$' OR length(trim(both '"' from x::text))%2<>0)) THEN RAISE EXCEPTION 'invalid ref samples'; END IF;
 IF NEW.samples @> '[false]'::jsonb THEN
  expected:='UNCONFIRMED';
  IF NOT EXISTS(SELECT 1 FROM jsonb_array_elements(NEW.samples) WITH ORDINALITY s(x,n) WHERE x='null'::jsonb OR (jsonb_typeof(x)='string' AND trim(both '"' from x::text)<>CASE WHEN n%2=1 THEN NEW.old_head ELSE NEW.old_target END)) THEN RAISE EXCEPTION 'unconfirmed samples require verified negative ref evidence'; END IF;
 ELSIF ROW(NEW.samples->>0,NEW.samples->>1) IS DISTINCT FROM ROW(NEW.samples->>2,NEW.samples->>3) THEN expected:='MOVING';
 ELSIF NEW.samples->>0 IS NULL AND NEW.samples->>1 IS NULL THEN expected:='BOTH_MISSING';
 ELSIF NEW.samples->>0 IS NULL THEN expected:='HEAD_MISSING';
 ELSIF NEW.samples->>1 IS NULL THEN expected:='TARGET_MISSING'; ELSE expected:='SYNCED'; END IF;
 h:=CASE WHEN expected IN ('MOVING','UNCONFIRMED') THEN NEW.old_head ELSE coalesce(NEW.samples->>0,NEW.old_head) END;
 t:=CASE WHEN expected IN ('MOVING','UNCONFIRMED') THEN NEW.old_target ELSE coalesce(NEW.samples->>1,NEW.old_target) END;
 IF NEW.ref_state<>expected OR NEW.new_head<>h OR NEW.new_target<>t OR NOT EXISTS(
  SELECT 1 FROM proposal_ref_poll q JOIN proposals p ON p.organization_id=q.organization_id AND p.id=q.proposal_id
  JOIN repositories r ON r.organization_id=p.organization_id AND r.id=p.repository_id
  WHERE q.organization_id=NEW.organization_id AND q.proposal_id=NEW.proposal_id AND p.repository_id=NEW.repository_id
   AND q.worker=NEW.worker AND q.attempt=NEW.attempt AND q.leased_until>clock_timestamp()
   AND q.proposal_version=NEW.prior_version AND p.version=NEW.prior_version AND q.repository_version=NEW.repository_version
   AND r.ref_configuration_version=NEW.repository_version AND q.repository_id=r.id AND r.provider='GITHUB' AND r.default_branch='main'
   AND q.remote_id=r.remote_id AND q.installation_id=r.installation_id AND q.branch=p.branch
   AND p.head_sha=NEW.old_head AND p.target_sha=NEW.old_target AND q.head_sha=p.head_sha AND q.target_sha=p.target_sha
   AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED')
   AND (ROW(h,t) IS DISTINCT FROM ROW(NEW.old_head,NEW.old_target) OR (q.ref_state<>expected AND (q.ref_state<>'INITIAL' OR expected<>'SYNCED')))
   AND NOT EXISTS(SELECT 1 FROM git_operations o WHERE o.organization_id=p.organization_id AND o.proposal_id=p.id
     AND o.kind NOT IN ('REVIEW_CHECK','PR_SYNC') AND o.state IN ('PENDING','RUNNING','UNKNOWN'))
   FOR SHARE OF q,p,r) THEN RAISE EXCEPTION 'ref observation requires its live frozen lease and changed current proposal'; END IF;
 NEW.created_transaction:=txid_current(); RETURN NEW;
END $$;
CREATE TRIGGER proposal_ref_observation_guard BEFORE INSERT ON proposal_ref_observations FOR EACH ROW EXECUTE FUNCTION proposal_ref_observation_guard();
CREATE TRIGGER proposal_ref_observation_immutable BEFORE UPDATE OR DELETE ON proposal_ref_observations FOR EACH ROW EXECUTE FUNCTION review_submission_immutable();
CREATE TRIGGER proposal_ref_observation_no_truncate BEFORE TRUNCATE ON proposal_ref_observations FOR EACH STATEMENT EXECUTE FUNCTION review_submission_immutable();
CREATE FUNCTION proposal_ref_observation_complete() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NOT EXISTS(SELECT 1 FROM proposals p JOIN proposal_ref_poll q ON q.organization_id=p.organization_id AND q.proposal_id=p.id
  JOIN audit_events a ON a.id=NEW.audit_id JOIN outbox e ON e.id=NEW.event_id
  WHERE p.organization_id=NEW.organization_id AND p.id=NEW.proposal_id AND p.version=NEW.applied_version
   AND p.head_sha=NEW.new_head AND p.target_sha=NEW.new_target AND p.active_review_snapshot_id IS NULL AND p.state<>'APPROVED'
   AND q.attempt=NEW.attempt AND q.worker IS NULL AND q.last_observation=NEW.id AND q.ref_state=NEW.ref_state
   AND a.organization_id=NEW.organization_id AND a.actor_id IS NULL AND a.operation_id IS NULL
   AND a.action='PROPOSAL_REFS_SYNCHRONIZED' AND a.entity_id=NEW.proposal_id AND a.before_ref=NEW.old_head AND a.after_ref=NEW.new_head AND a.result=NEW.ref_state
   AND e.organization_id=NEW.organization_id AND e.event_type='PROPOSAL_REFS_SYNCHRONIZED' AND e.entity_id=NEW.proposal_id
   AND e.payload=jsonb_build_object('observation_id',NEW.id,'prior_version',NEW.prior_version,'applied_version',NEW.applied_version,'state',NEW.ref_state)
 ) THEN RAISE EXCEPTION 'ref synchronization requires its exact proposal, audit, event and completed lease'; END IF;
 RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER proposal_ref_observation_complete AFTER INSERT ON proposal_ref_observations DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION proposal_ref_observation_complete();
CREATE INDEX proposal_ref_poll_due ON proposal_ref_poll(next_at,leased_until,proposal_id);
