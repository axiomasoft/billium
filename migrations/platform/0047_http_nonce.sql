-- Single-seller request admission is durable even if the operation rolls back.
SET LOCAL search_path = pg_catalog, pg_temp;
SET LOCAL lock_timeout = '2s';

CREATE TABLE __SCHEMA__.billium_http_nonce (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    nonce text COLLATE "C" NOT NULL CHECK (nonce ~ '^[0-9a-f]{32}$'),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, nonce)
);
CREATE INDEX billium_http_nonce_expiry ON __SCHEMA__.billium_http_nonce
    (tenant_id, installation_ref, seller_ref, environment, expires_at);

ALTER TABLE __SCHEMA__.billium_http_nonce ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_http_nonce FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_http_nonce AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_http_nonce AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
CREATE POLICY expired_only ON __SCHEMA__.billium_http_nonce AS RESTRICTIVE FOR DELETE TO billium_app
    USING (expires_at <= statement_timestamp());
GRANT SELECT, INSERT, DELETE ON __SCHEMA__.billium_http_nonce TO billium_app;
