-- Private staged AI-result imports. Session identity is proposal/bundle scoped;
-- result bytes remain in private object storage and are never written to Git here.
CREATE TABLE ai_import_sessions (
  id uuid PRIMARY KEY,
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  bundle_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  predecessor_id uuid REFERENCES ai_import_sessions(id),
  result_sha256 text NOT NULL CHECK(result_sha256~'^[a-f0-9]{64}$'),
  object_key text NOT NULL,
  export_head_sha text NOT NULL CHECK(export_head_sha~'^[a-f0-9]{40,128}$' AND length(export_head_sha)%2=0),
  state text NOT NULL CHECK(state IN ('READY','APPLIED','REJECTED','EXPIRED')),
  findings jsonb NOT NULL DEFAULT '[]'::jsonb CHECK(jsonb_typeof(findings)='array'),
  preview_digest text,
  applied_head_sha text,
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,bundle_id,proposal_id) REFERENCES export_bundles(organization_id,id,proposal_id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id),
  CHECK((state='APPLIED' AND applied_head_sha IS NOT NULL) OR state<>'APPLIED'),
  CHECK((predecessor_id IS NULL) OR predecessor_id<>id)
);
CREATE UNIQUE INDEX ai_import_result_replay ON ai_import_sessions(organization_id,bundle_id,result_sha256) WHERE state='APPLIED';
CREATE INDEX ai_import_actor_recent ON ai_import_sessions(organization_id,proposal_id,actor_id,created_at DESC);
CREATE INDEX ai_import_expiry ON ai_import_sessions(expires_at) WHERE state='READY';

CREATE FUNCTION ai_import_session_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP='DELETE' OR ROW(NEW.id,NEW.organization_id,NEW.proposal_id,NEW.bundle_id,NEW.actor_id,NEW.predecessor_id,NEW.result_sha256,NEW.object_key,NEW.export_head_sha,NEW.expires_at,NEW.created_at)
       IS DISTINCT FROM ROW(OLD.id,OLD.organization_id,OLD.proposal_id,OLD.bundle_id,OLD.actor_id,OLD.predecessor_id,OLD.result_sha256,OLD.object_key,OLD.export_head_sha,OLD.expires_at,OLD.created_at)
     OR OLD.state<>'READY' OR NEW.state NOT IN ('READY','APPLIED','REJECTED','EXPIRED') THEN
    RAISE EXCEPTION 'AI import session is immutable outside its staging lifecycle';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER ai_import_session_update BEFORE UPDATE OR DELETE ON ai_import_sessions FOR EACH ROW EXECUTE FUNCTION ai_import_session_guard();
CREATE FUNCTION ai_import_session_no_truncate() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'AI import sessions are durable'; END $$;
CREATE TRIGGER ai_import_session_truncate BEFORE TRUNCATE ON ai_import_sessions FOR EACH STATEMENT EXECUTE FUNCTION ai_import_session_no_truncate();

CREATE FUNCTION ai_import_session_admit() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.created_at>clock_timestamp() OR NOT EXISTS(
    SELECT 1 FROM export_bundles b JOIN proposals p ON p.id=b.proposal_id AND p.organization_id=b.organization_id
    JOIN memberships m ON m.organization_id=b.organization_id AND m.user_id=NEW.actor_id JOIN users u ON u.id=m.user_id
    WHERE b.id=NEW.bundle_id AND b.organization_id=NEW.organization_id AND b.proposal_id=NEW.proposal_id
      AND b.status='READY' AND b.expires_at>clock_timestamp() AND b.export_head_sha=NEW.export_head_sha
      AND p.state IN ('DRAFT','IN_REVIEW','CHANGES_REQUESTED','APPROVED') AND u.status='ACTIVE'
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN')
      AND (p.owner_id=NEW.actor_id OR p.author_id=NEW.actor_id OR EXISTS(SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=p.organization_id AND c.proposal_id=p.id AND c.user_id=NEW.actor_id AND c.access='EDIT'))
  ) THEN RAISE EXCEPTION 'AI import requires a current editable proposal and matching ready bundle'; END IF;
  IF NEW.predecessor_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM ai_import_sessions prior_session WHERE prior_session.id=NEW.predecessor_id AND prior_session.organization_id=NEW.organization_id AND prior_session.bundle_id=NEW.bundle_id AND prior_session.proposal_id=NEW.proposal_id AND prior_session.actor_id=NEW.actor_id AND prior_session.result_sha256<>NEW.result_sha256) THEN
    RAISE EXCEPTION 'AI import predecessor must be a prior result from the same scope';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER ai_import_session_insert BEFORE INSERT ON ai_import_sessions FOR EACH ROW EXECUTE FUNCTION ai_import_session_admit();
