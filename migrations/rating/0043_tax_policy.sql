ALTER TABLE __SCHEMA__.billium_idempotency_receipt
    DROP CONSTRAINT billium_receipt_session_kind,
    ADD CONSTRAINT billium_receipt_session_kind CHECK (
        (session_epoch IS NOT NULL) = (outcome = 'accepted' AND command_kind NOT IN (
            'platform.module.transition', 'platform.authority.route',
            'usage.fact_submit', 'usage.completeness.record.v1', 'usage.finality.register',
            'usage.aggregate.freeze.v1', 'rating.price_version.publish.v1', 'rating.book.v1',
            'execution.callback_custody', 'platform.history.apply', 'platform.history.resume',
            'rating.tax_policy.publish.v1'
        ))
    );

CREATE TABLE __SCHEMA__.billium_rating_tax_policy (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^txp_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    policy_ref text COLLATE "C" NOT NULL,
    policy_version text COLLATE "C" NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    body text NOT NULL CHECK ((jsonb_typeof(body::jsonb) = 'object'
        AND body::jsonb#>>'{pin,policyRef}' = policy_ref
        AND body::jsonb#>>'{pin,revision}' = revision::text
        AND body::jsonb#>>'{policy,policyRef}' = policy_ref
        AND body::jsonb#>>'{policy,policyVersion}' = policy_version) IS TRUE),
    UNIQUE (tenant_id,installation_ref,seller_ref,environment,policy_ref,revision),
    UNIQUE (tenant_id,installation_ref,seller_ref,environment,policy_ref,policy_version)
);
GRANT SELECT, INSERT (id,policy_ref,policy_version,revision,body)
    ON __SCHEMA__.billium_rating_tax_policy TO billium_app;
ALTER TABLE __SCHEMA__.billium_rating_tax_policy ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_rating_tax_policy FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_rating_tax_policy AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_rating_tax_policy AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_rating_tax_policy
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
