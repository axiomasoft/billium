SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_document_legal
    DROP CONSTRAINT billium_document_legal_document_type_check,
    DROP CONSTRAINT billium_document_legal_check,
    ADD CHECK (document_type IN ('invoice','credit_note','correction','act','upd')),
    ADD CHECK (document_type='invoice' OR original_legal_document_ref IS NOT NULL);
GRANT UPDATE (id) ON __SCHEMA__.billium_document_legal TO billium_app;

CREATE TABLE __SCHEMA__.billium_document_replacement (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    original_id text COLLATE "C" PRIMARY KEY,
    replacement_id text COLLATE "C" NOT NULL UNIQUE,
    reason text NOT NULL CHECK (octet_length(reason) BETWEEN 1 AND 1000),
    recorded_at timestamptz NOT NULL,
    CHECK (original_id <> replacement_id),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,original_id)
        REFERENCES __SCHEMA__.billium_document_legal (tenant_id,installation_ref,seller_ref,environment,id),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,replacement_id)
        REFERENCES __SCHEMA__.billium_document_legal (tenant_id,installation_ref,seller_ref,environment,id)
);
ALTER TABLE __SCHEMA__.billium_document_replacement ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_document_replacement FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_document_replacement AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_document_replacement AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_document_replacement
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_document_replacement TO billium_app;
GRANT INSERT (original_id,replacement_id,reason,recorded_at)
    ON __SCHEMA__.billium_document_replacement TO billium_app;
