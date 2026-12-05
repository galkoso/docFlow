-- Persist the exact expected tree and proposal version before an import Git
-- write. A retry can reconcile a provider commit without issuing a second one.
CREATE TABLE ai_import_apply_intents (
  session_id uuid PRIMARY KEY REFERENCES ai_import_sessions(id),
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  actor_id uuid NOT NULL,
  branch text NOT NULL CHECK(branch LIKE 'change/%' AND length(branch) BETWEEN 8 AND 100),
  expected_head_sha text NOT NULL CHECK(expected_head_sha~'^[a-f0-9]{40,128}$' AND length(expected_head_sha)%2=0),
  expected_version bigint NOT NULL CHECK(expected_version>0),
  preview_digest text NOT NULL CHECK(preview_digest~'^[a-f0-9]{64}$'),
  expected_tree jsonb NOT NULL CHECK(jsonb_typeof(expected_tree)='array' AND octet_length(expected_tree::text)<=4194304),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY(organization_id,proposal_id) REFERENCES proposals(organization_id,id),
  FOREIGN KEY(organization_id,actor_id) REFERENCES memberships(organization_id,user_id)
);
CREATE INDEX ai_import_apply_pending ON ai_import_apply_intents(organization_id,proposal_id,session_id);

CREATE FUNCTION ai_import_apply_intent_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP<>'INSERT' OR NEW.created_at>clock_timestamp() OR NOT EXISTS(
    SELECT 1 FROM ai_import_sessions s JOIN proposals p ON p.id=s.proposal_id AND p.organization_id=s.organization_id
    JOIN export_bundles b ON b.id=s.bundle_id AND b.organization_id=s.organization_id
    JOIN memberships m ON m.organization_id=s.organization_id AND m.user_id=NEW.actor_id
    JOIN users u ON u.id=m.user_id
    WHERE s.id=NEW.session_id AND s.organization_id=NEW.organization_id AND s.proposal_id=NEW.proposal_id
      AND s.actor_id=NEW.actor_id AND s.state='READY' AND s.preview_digest=NEW.preview_digest
      AND p.head_sha=NEW.expected_head_sha AND p.version=NEW.expected_version AND p.branch=NEW.branch
      AND b.status='READY' AND b.expires_at>clock_timestamp() AND u.status='ACTIVE'
      AND m.role IN ('CONTRIBUTOR','REVIEWER','MAINTAINER','ADMIN')
      AND (p.owner_id=NEW.actor_id OR p.author_id=NEW.actor_id OR EXISTS(
        SELECT 1 FROM proposal_collaborators c WHERE c.organization_id=s.organization_id
          AND c.proposal_id=s.proposal_id AND c.user_id=NEW.actor_id AND c.access='EDIT'))
  ) THEN RAISE EXCEPTION 'AI import apply intent requires current preview and edit authority'; END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER ai_import_apply_intent_insert BEFORE INSERT ON ai_import_apply_intents
  FOR EACH ROW EXECUTE FUNCTION ai_import_apply_intent_guard();
CREATE FUNCTION ai_import_apply_intent_immutable() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'AI import apply intents are durable'; END $$;
CREATE TRIGGER ai_import_apply_intent_update BEFORE UPDATE OR DELETE ON ai_import_apply_intents
  FOR EACH ROW EXECUTE FUNCTION ai_import_apply_intent_immutable();
CREATE TRIGGER ai_import_apply_intent_no_truncate BEFORE TRUNCATE ON ai_import_apply_intents
  FOR EACH STATEMENT EXECUTE FUNCTION ai_import_apply_intent_immutable();
