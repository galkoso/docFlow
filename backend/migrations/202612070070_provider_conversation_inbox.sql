-- Provider-originated conversation remains informational and separate from
-- site-authored discussion revisions, outbox delivery, and official reviews.
CREATE TABLE provider_conversation_sync (
  proposal_id uuid PRIMARY KEY REFERENCES proposal_pull_requests(proposal_id),
  state text NOT NULL CHECK(state IN ('WAITING','RUNNING')) DEFAULT 'WAITING',
  attempts integer NOT NULL DEFAULT 0 CHECK(attempts>=0),
  lease_owner uuid,
  leased_until timestamptz,
  next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  synced_at timestamptz,
  last_error text CHECK(last_error IS NULL OR last_error IN ('PROVIDER_UNAVAILABLE')),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  CHECK((state='RUNNING' AND lease_owner IS NOT NULL AND leased_until IS NOT NULL)
    OR (state='WAITING' AND lease_owner IS NULL AND leased_until IS NULL))
);
CREATE INDEX provider_conversation_sync_claim
  ON provider_conversation_sync(next_at,proposal_id)
  WHERE state IN ('WAITING','RUNNING');

CREATE TABLE provider_conversation_comments (
  proposal_id uuid NOT NULL REFERENCES proposal_pull_requests(proposal_id),
  provider_comment_id bigint NOT NULL CHECK(provider_comment_id>0),
  provider_comment_node_id text NOT NULL CHECK(length(provider_comment_node_id) BETWEEN 1 AND 255
    AND provider_comment_node_id~'^[A-Za-z0-9_+=/-]+$'),
  author text NOT NULL CHECK(length(author) BETWEEN 1 AND 100),
  body text NOT NULL CHECK(length(body)<=65536),
  created_at timestamptz NOT NULL,
  provider_updated_at timestamptz NOT NULL,
  first_seen_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  last_seen_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY(proposal_id,provider_comment_id),
  UNIQUE(proposal_id,provider_comment_node_id),
  CHECK(provider_updated_at>=created_at)
);
CREATE INDEX provider_conversation_comments_order
  ON provider_conversation_comments(proposal_id,created_at,provider_comment_id);

CREATE FUNCTION provider_conversation_scope_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS(SELECT 1 FROM proposal_pull_requests b
    WHERE b.proposal_id=NEW.proposal_id AND b.pr_number>0) THEN
    RAISE EXCEPTION 'provider conversation requires linked PR';
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER provider_conversation_sync_scope BEFORE INSERT OR UPDATE ON provider_conversation_sync
  FOR EACH ROW EXECUTE FUNCTION provider_conversation_scope_guard();
CREATE TRIGGER provider_conversation_comment_scope BEFORE INSERT OR UPDATE ON provider_conversation_comments
  FOR EACH ROW EXECUTE FUNCTION provider_conversation_scope_guard();
