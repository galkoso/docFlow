-- Operational retry scheduling only. Negative proof and publication authority
-- still come exclusively from review_check_revocations and its atomic journal.
CREATE TABLE review_check_revocation_backoff (
 target_operation uuid PRIMARY KEY REFERENCES review_check_intents(operation_id),
 reason text NOT NULL CHECK(reason IN ('UNCHANGED','BUSY','QUOTA','COOLDOWN','STALE','INVALID_RECORD','UNAVAILABLE')),
 until_at timestamptz NOT NULL,
 updated_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX review_check_positive_candidates ON review_check_intents(created_at,operation_id)
 WHERE purpose='EVALUATION' AND result IN ('PENDING','SUCCESS');
CREATE INDEX review_check_failed_runs ON review_check_results(check_operation)
 WHERE result='FAILURE';
