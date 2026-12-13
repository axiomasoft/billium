SET LOCAL search_path = pg_catalog, pg_temp;

ALTER TABLE __SCHEMA__.billium_fiscal_intent
    ADD COLUMN lookup_attempts integer NOT NULL DEFAULT 0 CHECK (lookup_attempts BETWEEN 0 AND 6);
GRANT UPDATE (lookup_attempts) ON __SCHEMA__.billium_fiscal_intent TO billium_app;

ALTER TABLE __SCHEMA__.billium_execution_cash_effect
    DROP CONSTRAINT billium_execution_cash_effect_observation_check,
    ADD CHECK (observation::jsonb->>'schema' IN ('payment.observation.v1','payment.effect.outcome.v1'));

CREATE TABLE __SCHEMA__.billium_execution_callback_material (
    evidence_ref text COLLATE "C" PRIMARY KEY,
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    namespace text COLLATE "C" NOT NULL,
    root_ref text COLLATE "C" NOT NULL,
    operation_ref text COLLATE "C" NOT NULL,
    provider_revision bigint NOT NULL CHECK (provider_revision > 0),
    operation_revision bigint NOT NULL CHECK (operation_revision > 0),
    source_lineage text NOT NULL,
    source_sequence bigint CHECK (source_sequence > 0),
    material text NOT NULL,
    payload text NOT NULL,
    UNIQUE (tenant_id,installation_ref,seller_ref,environment,namespace,operation_ref,provider_revision),
    UNIQUE (tenant_id,installation_ref,seller_ref,environment,namespace,root_ref,source_lineage,source_sequence),
    FOREIGN KEY (tenant_id,installation_ref,seller_ref,environment,namespace,evidence_ref)
        REFERENCES __SCHEMA__.billium_execution_provider_evidence
        (tenant_id,installation_ref,seller_ref,environment,namespace,id)
);
INSERT INTO __SCHEMA__.billium_execution_callback_material
    (evidence_ref,tenant_id,installation_ref,seller_ref,environment,namespace,root_ref,operation_ref,
     provider_revision,operation_revision,source_lineage,source_sequence,material,payload)
SELECT cash.evidence_ref,cash.tenant_id,cash.installation_ref,cash.seller_ref,cash.environment,cash.namespace,
    attempt.operation_ref,attempt.operation_ref,1,1,
    cash.observation::jsonb->>'sourceLineage',(cash.observation::jsonb->>'sourceSequence')::bigint,
    jsonb_build_object('providerEventId',evidence.provider_event_id,'stableEffectId',cash.stable_effect_id,
        'operationRef',attempt.operation_ref,'merchantAccountRef',cash.account_ref,
        'money',jsonb_build_object('minor',cash.actual_minor::text,'currency',cash.currency),
        'observedAt',cash.observation::jsonb->>'observedAt')::text,
    cash.observation
FROM __SCHEMA__.billium_execution_cash_effect cash
JOIN __SCHEMA__.billium_execution_attempt attempt ON attempt.id=cash.attempt_ref
JOIN __SCHEMA__.billium_execution_provider_evidence evidence ON evidence.id=cash.evidence_ref;

ALTER TABLE __SCHEMA__.billium_execution_callback_material ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_execution_callback_material FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_execution_callback_material AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id',true),'')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_execution_callback_material AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref',true),''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref',true),''))
       AND environment = (SELECT nullif(current_setting('billium.environment',true),'')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_execution_callback_material
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT ON __SCHEMA__.billium_execution_callback_material TO billium_app;
GRANT INSERT (evidence_ref,namespace,root_ref,operation_ref,provider_revision,operation_revision,
    source_lineage,source_sequence,material,payload) ON __SCHEMA__.billium_execution_callback_material TO billium_app;
