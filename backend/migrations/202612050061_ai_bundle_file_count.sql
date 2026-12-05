-- Archive telemetry counts every actual ZIP entry, including both sides of
-- changed documents, the manifest, sanitized image previews, and context files.
ALTER TABLE export_bundles DROP CONSTRAINT export_bundles_file_count_check;
ALTER TABLE export_bundles ADD CONSTRAINT export_bundles_file_count_check
  CHECK(file_count IS NULL OR file_count BETWEEN 0 AND 5000);
