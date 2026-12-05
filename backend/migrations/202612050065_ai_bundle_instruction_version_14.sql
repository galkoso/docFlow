-- Instruction version 1.4 requires exact reviewed/unreviewed document coverage
-- in external results. Preserve immutable records produced by earlier versions.
ALTER TABLE export_bundles
  DROP CONSTRAINT export_bundles_instructions_version_check,
  ADD CONSTRAINT export_bundles_instructions_version_check
    CHECK(instructions_version IN ('1.0','1.3','1.4'));
