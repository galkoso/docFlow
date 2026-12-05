-- Instruction version 1.5 documents the typed catalog-order result action.
ALTER TABLE export_bundles
  DROP CONSTRAINT export_bundles_instructions_version_check,
  ADD CONSTRAINT export_bundles_instructions_version_check
    CHECK(instructions_version IN ('1.0','1.3','1.4','1.5'));
