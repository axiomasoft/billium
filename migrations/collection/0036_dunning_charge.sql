CREATE TABLE __SCHEMA__.billium_collection_recurring_owner (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^rco_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    agreement_ref text COLLATE "C" NOT NULL,
    component_ref text COLLATE "C" NOT NULL,
    body text NOT NULL CHECK (jsonb_typeof(body::jsonb) = 'object'),
    UNIQUE (tenant_id,installation_ref,seller_ref,environment,agreement_ref,component_ref)
);

CREATE TABLE __SCHEMA__.billium_collection_charge (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^cau_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    case_id text COLLATE "C" NOT NULL,
    completed boolean NOT NULL DEFAULT false,
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,namespace,id)
        REFERENCES __SCHEMA__.billium_collection_authorization (tenant_id,installation_ref,seller_ref,environment,namespace,id),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,namespace,case_id)
        REFERENCES __SCHEMA__.billium_collection_dunning_case (tenant_id,installation_ref,seller_ref,environment,namespace,id)
);
CREATE UNIQUE INDEX billium_collection_active_charge ON __SCHEMA__.billium_collection_charge (case_id) WHERE NOT completed;

ALTER TABLE __SCHEMA__.billium_collection_dunning_case ADD COLUMN emitted_signals text[] NOT NULL DEFAULT '{}';
GRANT UPDATE (emitted_signals) ON __SCHEMA__.billium_collection_dunning_case TO billium_app;

DO $$
DECLARE tab text;
BEGIN
    FOREACH tab IN ARRAY ARRAY['billium_collection_recurring_owner','billium_collection_charge'] LOOP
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
GRANT INSERT (id,namespace,agreement_ref,component_ref,body), UPDATE (body)
    ON __SCHEMA__.billium_collection_recurring_owner TO billium_app;
GRANT INSERT (id,namespace,case_id), UPDATE (completed)
    ON __SCHEMA__.billium_collection_charge TO billium_app;
