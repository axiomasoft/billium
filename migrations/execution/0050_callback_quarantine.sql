SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_execution_invoice_binding
    ADD COLUMN allow_partial_settlement boolean NOT NULL DEFAULT false;
GRANT INSERT (allow_partial_settlement)
    ON __SCHEMA__.billium_execution_invoice_binding TO billium_app;

CREATE TABLE __SCHEMA__.billium_execution_callback_quarantine (
    evidence_ref text COLLATE "C" PRIMARY KEY,
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    provider_event_id text COLLATE "C" NOT NULL,
    operation_ref text COLLATE "C",
    attempt_ref text COLLATE "C",
    reason text NOT NULL,
    detail text NOT NULL DEFAULT '',
    recorded_at timestamptz NOT NULL,
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,namespace,evidence_ref)
        REFERENCES __SCHEMA__.billium_execution_provider_evidence
        (tenant_id,installation_ref,seller_ref,environment,namespace,id)
);

CREATE INDEX billium_execution_callback_quarantine_op
    ON __SCHEMA__.billium_execution_callback_quarantine
    (tenant_id,installation_ref,seller_ref,environment,namespace,operation_ref,recorded_at);

ALTER TABLE __SCHEMA__.billium_execution_callback_quarantine ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_execution_callback_quarantine FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_execution_callback_quarantine AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_execution_callback_quarantine AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_execution_callback_quarantine
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_execution_callback_quarantine TO billium_app;
GRANT INSERT (evidence_ref,namespace,provider_event_id,operation_ref,attempt_ref,reason,detail,recorded_at)
    ON __SCHEMA__.billium_execution_callback_quarantine TO billium_app;
