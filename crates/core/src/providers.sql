-- Additive tables keep existing local-v1 services and their history intact.
CREATE TABLE IF NOT EXISTS providers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    protocol TEXT NOT NULL CHECK (protocol IN ('openai','openai_chat','claude')),
    url TEXT NOT NULL,
    models TEXT NOT NULL,
    custom_models TEXT NOT NULL,
    default_model TEXT NOT NULL,
    is_default INTEGER NOT NULL CHECK (is_default IN (0,1)),
    credential_ref TEXT NOT NULL UNIQUE
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS one_default_provider ON providers(is_default) WHERE is_default=1;

-- The credential belongs to the provider. Service versions are still scoped to
-- a single root, model and delegation grant. Historical tasks retain their IDs.
CREATE TABLE IF NOT EXISTS provider_services (
    service_id TEXT PRIMARY KEY REFERENCES services,
    provider_id TEXT NOT NULL REFERENCES providers ON DELETE CASCADE
) STRICT;
CREATE INDEX IF NOT EXISTS provider_bindings ON provider_services(provider_id);

CREATE VIEW IF NOT EXISTS active_services AS
    SELECT s.id, s.root_id, s.url, s.model, s.allow_delegation, s.created_at,
           p.id AS provider_id, coalesce(p.protocol, 'openai') AS protocol,
           coalesce(p.credential_ref, s.credential_ref) AS credential_ref,
           coalesce(p.credential_ref, s.credential_ref) IS NOT NULL AS configured
    FROM bound_services s
    LEFT JOIN provider_services ps ON ps.service_id=s.id
    LEFT JOIN providers p ON p.id=ps.provider_id;

-- Keep failed vault removals retryable across restarts.
CREATE TABLE IF NOT EXISTS retired_provider_keys (credential_ref TEXT PRIMARY KEY) STRICT;
