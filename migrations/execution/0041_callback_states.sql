SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_execution_attempt
    ADD COLUMN actual_minor bigint CHECK (actual_minor > 0);
UPDATE __SCHEMA__.billium_execution_attempt attempt SET actual_minor=cash.actual_minor
    FROM __SCHEMA__.billium_execution_cash_effect cash WHERE cash.attempt_ref=attempt.id;
ALTER TABLE __SCHEMA__.billium_execution_capacity
    ADD COLUMN financial_hold boolean NOT NULL DEFAULT false;
GRANT UPDATE (actual_minor) ON __SCHEMA__.billium_execution_attempt TO billium_app;
GRANT UPDATE (financial_hold) ON __SCHEMA__.billium_execution_capacity TO billium_app;

CREATE TABLE __SCHEMA__.billium_execution_hold_resolution (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    resolution_ref text COLLATE "C" NOT NULL,
    request text NOT NULL,
    payload text NOT NULL,
    PRIMARY KEY (tenant_id,installation_ref,seller_ref,environment,namespace,resolution_ref)
);
ALTER TABLE __SCHEMA__.billium_execution_hold_resolution ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_execution_hold_resolution FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_execution_hold_resolution AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_execution_hold_resolution AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_execution_hold_resolution
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_execution_hold_resolution TO billium_app;
GRANT INSERT (namespace,resolution_ref,request,payload) ON __SCHEMA__.billium_execution_hold_resolution TO billium_app;
