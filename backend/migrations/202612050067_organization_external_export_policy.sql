ALTER TABLE organizations
    ADD COLUMN external_ai_export_enabled boolean NOT NULL DEFAULT true;

CREATE FUNCTION bump_policy_version_for_external_export_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.external_ai_export_enabled IS DISTINCT FROM OLD.external_ai_export_enabled THEN
        NEW.policy_version := OLD.policy_version + 1;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER organizations_external_export_policy_version
BEFORE UPDATE OF external_ai_export_enabled ON organizations
FOR EACH ROW EXECUTE FUNCTION bump_policy_version_for_external_export_change();
