-- Instruction content advanced to 1.3 when the bundle gained additional
-- untrusted-input and shared-coverage guidance. Keep older immutable exports
-- valid while allowing new records to truthfully pin the current version.
ALTER TABLE export_bundles
  DROP CONSTRAINT export_bundles_instructions_version_check,
  ADD CONSTRAINT export_bundles_instructions_version_check
    CHECK(instructions_version IN ('1.0','1.3'));
