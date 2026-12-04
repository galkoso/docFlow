-- Repository full names are provider-verified metadata used to resolve links
-- only within repositories already registered to an organization/install.
ALTER TABLE repositories ADD COLUMN github_full_name text;
ALTER TABLE repositories ADD CONSTRAINT repositories_github_full_name_format
  CHECK (github_full_name IS NULL OR github_full_name ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$');
CREATE UNIQUE INDEX repositories_registered_full_name
  ON repositories (organization_id, installation_id, lower(github_full_name))
  WHERE github_full_name IS NOT NULL;

-- Development code repositories are separate from the specification book
-- repositories, so proposal creation/listing cannot accidentally target them.
CREATE TABLE development_repositories (
  id uuid PRIMARY KEY,
  organization_id uuid NOT NULL REFERENCES organizations(id),
  provider text NOT NULL CHECK (provider='GITHUB'),
  remote_id text NOT NULL CHECK (remote_id ~ '^[1-9][0-9]{0,19}$'),
  installation_id text NOT NULL CHECK (installation_id ~ '^[1-9][0-9]{0,19}$'),
  github_full_name text NOT NULL CHECK (github_full_name ~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'),
  default_branch text NOT NULL DEFAULT 'main' CHECK (default_branch='main'),
  UNIQUE (organization_id,id),
  UNIQUE (organization_id,installation_id,remote_id)
);
CREATE UNIQUE INDEX development_repositories_registered_name
  ON development_repositories (organization_id,installation_id,lower(github_full_name));
