SET LOCAL search_path = pg_catalog, pg_temp;

CREATE TABLE __SCHEMA__.billium_execution_invoice_binding (
    reservation_ref text COLLATE "C" PRIMARY KEY,
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    invoice_id text COLLATE "C" NOT NULL,
    invoice_ref text NOT NULL,
    payment_method text NOT NULL,
    deadline timestamptz NOT NULL,
    late_policy text NOT NULL CHECK (late_policy IN ('settlement_review','allow_started_before_deadline')),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,namespace,reservation_ref)
        REFERENCES __SCHEMA__.billium_execution_reservation
        (tenant_id,installation_ref,seller_ref,environment,namespace,id),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,billing_account_ref,currency,invoice_id)
        REFERENCES __SCHEMA__.billium_invoice
        (tenant_id,installation_ref,seller_ref,environment,billing_account_ref,currency,id)
);

CREATE INDEX billium_execution_invoice_binding_lookup
    ON __SCHEMA__.billium_execution_invoice_binding
    (tenant_id,installation_ref,seller_ref,environment,namespace,billing_account_ref,invoice_id,reservation_ref);

ALTER TABLE __SCHEMA__.billium_execution_invoice_binding ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_execution_invoice_binding FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_execution_invoice_binding AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_execution_invoice_binding AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_execution_invoice_binding
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_execution_invoice_binding TO billium_app;
GRANT INSERT (reservation_ref,namespace,billing_account_ref,currency,invoice_id,invoice_ref,payment_method,deadline,late_policy)
    ON __SCHEMA__.billium_execution_invoice_binding TO billium_app;
