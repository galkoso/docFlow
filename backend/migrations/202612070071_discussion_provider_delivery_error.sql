ALTER TABLE discussion_provider_dispatch
  ADD COLUMN last_error text CHECK(last_error IS NULL OR last_error IN ('PROVIDER_UNAVAILABLE'));
