-- Provider conversation delivery is separately journaled from internal review.
CREATE TABLE discussion_provider_dispatch (
  event_id uuid PRIMARY KEY REFERENCES outbox(id),
  organization_id uuid NOT NULL,
  proposal_id uuid NOT NULL,
  thread_id uuid NOT NULL,
  revision_id uuid NOT NULL UNIQUE REFERENCES discussion_revisions(id),
  state text NOT NULL CHECK(state IN ('WAITING','RUNNING','DELIVERED')),
  reason text NOT NULL CHECK(reason IN ('QUEUED','CLAIMED','RETRY','DELIVERED')),
  attempts integer NOT NULL DEFAULT 0 CHECK(attempts>=0),
  lease_owner uuid,
  leased_until timestamptz,
  next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  provider_comment_id bigint CHECK(provider_comment_id>0),
  provider_comment_node_id text CHECK(provider_comment_node_id IS NULL OR (length(provider_comment_node_id) BETWEEN 1 AND 255 AND provider_comment_node_id~'^[A-Za-z0-9_+=/-]+$')),
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  FOREIGN KEY(organization_id,proposal_id,thread_id) REFERENCES discussion_threads(organization_id,proposal_id,id),
  CHECK((state='RUNNING' AND lease_owner IS NOT NULL AND leased_until IS NOT NULL)
    OR (state<>'RUNNING' AND lease_owner IS NULL AND leased_until IS NULL)),
  CHECK((state='DELIVERED' AND provider_comment_id IS NOT NULL AND provider_comment_node_id IS NOT NULL AND reason='DELIVERED')
    OR (state<>'DELIVERED' AND provider_comment_id IS NULL AND provider_comment_node_id IS NULL))
);
CREATE INDEX discussion_provider_dispatch_claim
  ON discussion_provider_dispatch(next_at,created_at,event_id)
  WHERE state IN ('WAITING','RUNNING');

CREATE FUNCTION discussion_provider_dispatch_insert_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.state<>'RUNNING' OR NEW.reason<>'CLAIMED' OR NEW.attempts<>1
    OR NEW.lease_owner IS NULL OR NEW.leased_until<=clock_timestamp()
    OR NOT EXISTS(
      SELECT 1 FROM outbox e JOIN discussion_revisions d ON d.event_id=e.id
      JOIN discussion_threads t ON t.id=d.thread_id AND t.organization_id=d.organization_id AND t.proposal_id=d.proposal_id
      WHERE e.id=NEW.event_id AND e.organization_id=NEW.organization_id AND e.entity_id=NEW.proposal_id
        AND e.event_type='DISCUSSION_CHANGED' AND e.payload->>'thread_id'=NEW.thread_id::text
        AND e.payload->>'revision_id'=NEW.revision_id::text AND e.payload->>'kind'=d.kind
        AND d.kind IN ('OPEN','REPLY') AND d.body IS NOT NULL
        AND d.organization_id=NEW.organization_id AND d.proposal_id=NEW.proposal_id AND d.thread_id=NEW.thread_id
    ) THEN
    RAISE EXCEPTION 'discussion provider dispatch requires exact site comment event';
  END IF;
  RETURN NEW;
END $$;

CREATE TRIGGER discussion_provider_dispatch_insert
  BEFORE INSERT ON discussion_provider_dispatch
  FOR EACH ROW EXECUTE FUNCTION discussion_provider_dispatch_insert_guard();

CREATE FUNCTION discussion_provider_dispatch_transition_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF ROW(NEW.event_id,NEW.organization_id,NEW.proposal_id,NEW.thread_id,NEW.revision_id)
      IS DISTINCT FROM ROW(OLD.event_id,OLD.organization_id,OLD.proposal_id,OLD.thread_id,OLD.revision_id)
    OR OLD.state='DELIVERED'
    OR (OLD.state='RUNNING' AND (NEW.lease_owner IS DISTINCT FROM OLD.lease_owner OR NEW.attempts<>OLD.attempts)
      AND NEW.state NOT IN ('WAITING','DELIVERED'))
    OR (NEW.state='DELIVERED' AND (OLD.state<>'RUNNING' OR OLD.lease_owner IS NULL
      OR OLD.leased_until<=clock_timestamp() OR NEW.attempts<>OLD.attempts
      OR NEW.reason<>'DELIVERED' OR NEW.provider_comment_id IS NULL OR NEW.provider_comment_node_id IS NULL))
    OR (NEW.state='RUNNING' AND (NEW.lease_owner IS NULL OR NEW.leased_until<=clock_timestamp()
      OR NEW.attempts<1 OR NEW.reason<>'CLAIMED'))
    OR (NEW.state='WAITING' AND (NEW.lease_owner IS NOT NULL OR NEW.leased_until IS NOT NULL
      OR NEW.provider_comment_id IS NOT NULL OR NEW.provider_comment_node_id IS NOT NULL
      OR NEW.reason<>'RETRY')) THEN
    RAISE EXCEPTION 'invalid discussion provider dispatch transition';
  END IF;
  NEW.updated_at=clock_timestamp();
  RETURN NEW;
END $$;
CREATE TRIGGER discussion_provider_dispatch_transition
  BEFORE UPDATE ON discussion_provider_dispatch
  FOR EACH ROW EXECUTE FUNCTION discussion_provider_dispatch_transition_guard();
