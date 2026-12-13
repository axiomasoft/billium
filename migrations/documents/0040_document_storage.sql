SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_document_render_request
    ADD COLUMN request_order bigint GENERATED ALWAYS AS IDENTITY;

CREATE TABLE __SCHEMA__.billium_document_storage (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^blb_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    request_id text COLLATE "C" NOT NULL UNIQUE,
    status text NOT NULL CHECK (status IN ('uploading','uploaded','orphaned','attached','deleting','deleted')),
    pinned_until timestamptz,
    body text NOT NULL CHECK (jsonb_typeof(body::jsonb)='object'),
    diagnostics text NOT NULL CHECK (jsonb_typeof(diagnostics::jsonb)='object'),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,request_id)
        REFERENCES __SCHEMA__.billium_document_render_request (tenant_id,installation_ref,seller_ref,environment,id)
);

CREATE TABLE __SCHEMA__.billium_document_render_diagnostic (
    request_id text COLLATE "C" PRIMARY KEY,
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    body text NOT NULL CHECK (jsonb_typeof(body::jsonb)='object'),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,request_id)
        REFERENCES __SCHEMA__.billium_document_render_request (tenant_id,installation_ref,seller_ref,environment,id)
);

DO $$
DECLARE tab text;
BEGIN
    FOREACH tab IN ARRAY ARRAY['billium_document_storage','billium_document_render_diagnostic'] LOOP
        EXECUTE format('ALTER TABLE __SCHEMA__.%I ENABLE ROW LEVEL SECURITY', tab);
        EXECUTE format('ALTER TABLE __SCHEMA__.%I FORCE ROW LEVEL SECURITY', tab);
        EXECUTE format('CREATE POLICY axg_tenant ON __SCHEMA__.%I AS RESTRICTIVE TO billium_app
            USING (tenant_id = (SELECT nullif(current_setting(''billium.tenant_id'',true),'''')))', tab);
        EXECUTE format('CREATE POLICY axg_scope_seller ON __SCHEMA__.%I AS PERMISSIVE TO billium_app
            USING (installation_ref = (SELECT nullif(current_setting(''billium.installation_ref'',true),''''))
               AND seller_ref = (SELECT nullif(current_setting(''billium.seller_ref'',true),''''))
               AND environment = (SELECT nullif(current_setting(''billium.environment'',true),'''')))', tab);
        EXECUTE format('GRANT SELECT ON __SCHEMA__.%I TO billium_app', tab);
    END LOOP;
END $$;

GRANT INSERT(id,request_id,status,pinned_until,body,diagnostics), UPDATE(status)
    ON __SCHEMA__.billium_document_storage TO billium_app;
GRANT INSERT(request_id,body) ON __SCHEMA__.billium_document_render_diagnostic TO billium_app;
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_document_render_diagnostic
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();

INSERT INTO __SCHEMA__.billium_document_storage
    (id,tenant_id,installation_ref,seller_ref,environment,request_id,status,body,diagnostics)
SELECT id,tenant_id,installation_ref,seller_ref,environment,request_id,'attached',
    jsonb_build_object('blobRef',id,'outputDigest',output_digest,'contentType',content_type,
        'byteSize',byte_size::text)::text,'{}'
FROM __SCHEMA__.billium_document_render_blob;
