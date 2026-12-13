SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_document_delivery
    ADD UNIQUE (tenant_id,installation_ref,seller_ref,environment,id);

CREATE TABLE __SCHEMA__.billium_document_delivery_history (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^dst_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    attempt_id text COLLATE "C" NOT NULL,
    version bigint NOT NULL CHECK (version > 1),
    body text NOT NULL CHECK (jsonb_typeof(body::jsonb) = 'object'),
    UNIQUE (attempt_id,version),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,attempt_id)
        REFERENCES __SCHEMA__.billium_document_delivery
            (tenant_id,installation_ref,seller_ref,environment,id)
);

ALTER TABLE __SCHEMA__.billium_document_delivery_history ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_document_delivery_history FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_document_delivery_history AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_document_delivery_history AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_document_delivery_history
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_document_delivery_history TO billium_app;
GRANT INSERT (id,attempt_id,version,body)
    ON __SCHEMA__.billium_document_delivery_history TO billium_app;
GRANT UPDATE (id) ON __SCHEMA__.billium_document_delivery TO billium_app;
