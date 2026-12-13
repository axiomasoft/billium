SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_fiscal_policy
    DROP CONSTRAINT billium_fiscal_policy_operation_kind_check,
    ADD CHECK (operation_kind IN ('charge','capture','refund','correction'));
CREATE UNIQUE INDEX billium_fiscal_correction_basis ON __SCHEMA__.billium_fiscal_intent
    (tenant_id,installation_ref,seller_ref,environment,namespace,attempt_ref,(body::jsonb->>'correctionBasisRef'))
    WHERE body::jsonb->>'correctionBasisRef' IS NOT NULL;

ALTER TABLE __SCHEMA__.billium_fiscal_projection
    ADD COLUMN status text NOT NULL DEFAULT 'registered'
        CHECK (status IN ('pending','unknown','registered','rejected_terminal'));
DO $$
DECLARE constraint_name text;
BEGIN
    SELECT conname INTO STRICT constraint_name FROM pg_constraint
        WHERE conrelid='__SCHEMA__.billium_fiscal_projection'::regclass AND contype='u';
    EXECUTE format('ALTER TABLE __SCHEMA__.billium_fiscal_projection DROP CONSTRAINT %I',constraint_name);
END $$;
ALTER TABLE __SCHEMA__.billium_fiscal_projection ADD UNIQUE
    (tenant_id,installation_ref,seller_ref,environment,namespace,attempt_ref,status);
GRANT INSERT (status) ON __SCHEMA__.billium_fiscal_projection TO billium_app;
