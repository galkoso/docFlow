-- Preserve the identity of each AI suggestion within its import session and
-- durably record the selected suggestions in the immutable apply intent.
ALTER TABLE product_questions ADD COLUMN source_item_id text;
ALTER TABLE product_questions DROP CONSTRAINT product_questions_check;
ALTER TABLE product_questions ADD CONSTRAINT product_questions_source_item_check
  CHECK(source_item_id IS NULL OR (source='IMPORTED' AND length(source_item_id) BETWEEN 1 AND 200 AND source_item_id !~ '[[:cntrl:]]'));
CREATE UNIQUE INDEX product_question_import_item
  ON product_questions(organization_id,proposal_id,source_reference,source_item_id)
  WHERE source='IMPORTED' AND source_item_id IS NOT NULL;

ALTER TABLE ai_import_apply_intents
  ADD COLUMN selected_questions jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK(jsonb_typeof(selected_questions)='array' AND octet_length(selected_questions::text)<=1048576);
