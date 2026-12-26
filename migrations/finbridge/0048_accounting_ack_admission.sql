-- Subscription ACK admission state, expected-version transition journal,
-- and compatible owner/generation storage for billium_accounting_ack.
SET LOCAL search_path = pg_catalog, pg_temp;
SET LOCAL lock_timeout = '2s';

ALTER TABLE __SCHEMA__.billium_accounting_ack
    ADD COLUMN owner_ref text CHECK (owner_ref IS NULL OR octet_length(owner_ref) BETWEEN 1 AND 200),
    ADD COLUMN generation bigint CHECK (generation IS NULL OR generation >= 1),
    ADD CONSTRAINT billium_accounting_ack_owner_generation_pair
        CHECK ((owner_ref IS NULL) = (generation IS NULL));

GRANT INSERT (owner_ref, generation), UPDATE (owner_ref, generation)
    ON __SCHEMA__.billium_accounting_ack TO billium_app;

CREATE TABLE __SCHEMA__.billium_accounting_ack_admission (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    subscriber text COLLATE "C" NOT NULL CHECK (octet_length(subscriber) BETWEEN 1 AND 200),
    state text NOT NULL DEFAULT 'frozen' CHECK (state IN ('frozen', 'active')),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    owner_ref text CHECK (owner_ref IS NULL OR octet_length(owner_ref) BETWEEN 1 AND 200),
    previous_owner_ref text CHECK (previous_owner_ref IS NULL OR octet_length(previous_owner_ref) BETWEEN 1 AND 200),
    last_operation_ref text COLLATE "C" NOT NULL CHECK (octet_length(last_operation_ref) BETWEEN 1 AND 200),
    updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber),
    CHECK ((state = 'active') = (owner_ref IS NOT NULL)),
    CHECK (state <> 'active' OR generation >= 1)
);
ALTER TABLE __SCHEMA__.billium_accounting_ack_admission ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_accounting_ack_admission FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_accounting_ack_admission AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_accounting_ack_admission AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
GRANT SELECT,
    INSERT (subscriber, state, generation, owner_ref, previous_owner_ref, last_operation_ref),
    UPDATE (state, generation, owner_ref, previous_owner_ref, last_operation_ref, updated_at)
    ON __SCHEMA__.billium_accounting_ack_admission TO billium_app;

CREATE TABLE __SCHEMA__.billium_accounting_ack_transition (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    subscriber text COLLATE "C" NOT NULL CHECK (octet_length(subscriber) BETWEEN 1 AND 200),
    operation_ref text COLLATE "C" NOT NULL CHECK (octet_length(operation_ref) BETWEEN 1 AND 200),
    action text NOT NULL CHECK (action IN ('open_closed', 'freeze', 'assign')),
    expected_generation bigint NOT NULL CHECK (expected_generation >= 0),
    next_generation bigint NOT NULL CHECK (next_generation >= 0),
    resulting_state text NOT NULL CHECK (resulting_state IN ('frozen', 'active')),
    previous_owner_ref text CHECK (previous_owner_ref IS NULL OR octet_length(previous_owner_ref) BETWEEN 1 AND 200),
    owner_ref text CHECK (owner_ref IS NULL OR octet_length(owner_ref) BETWEEN 1 AND 200),
    request_digest text NOT NULL CHECK (request_digest ~ '^sha256:[0-9a-f]{64}$'),
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber, operation_ref),
    UNIQUE (tenant_id, installation_ref, seller_ref, environment, subscriber, action, next_generation),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, subscriber)
        REFERENCES __SCHEMA__.billium_accounting_ack_admission
            (tenant_id, installation_ref, seller_ref, environment, subscriber),
    CHECK ((resulting_state = 'active') = (owner_ref IS NOT NULL)),
    CHECK (
        (action = 'open_closed' AND expected_generation = 0 AND next_generation = 0 AND resulting_state = 'frozen' AND owner_ref IS NULL AND previous_owner_ref IS NULL)
        OR (action = 'freeze' AND next_generation = expected_generation AND resulting_state = 'frozen' AND owner_ref IS NULL)
        OR (action = 'assign' AND next_generation = expected_generation + 1 AND resulting_state = 'active' AND owner_ref IS NOT NULL)
    )
);
ALTER TABLE __SCHEMA__.billium_accounting_ack_transition ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_accounting_ack_transition FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_accounting_ack_transition AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_accounting_ack_transition AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_accounting_ack_transition
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT,
    INSERT (subscriber, operation_ref, action, expected_generation, next_generation,
            resulting_state, previous_owner_ref, owner_ref, request_digest)
    ON __SCHEMA__.billium_accounting_ack_transition TO billium_app;

CREATE TABLE __SCHEMA__.billium_accounting_ack_receipt (
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    subscriber text COLLATE "C" NOT NULL CHECK (octet_length(subscriber) BETWEEN 1 AND 200),
    attempt_ref text COLLATE "C" NOT NULL CHECK (octet_length(attempt_ref) BETWEEN 1 AND 200),
    owner_ref text NOT NULL CHECK (octet_length(owner_ref) BETWEEN 1 AND 200),
    generation bigint NOT NULL CHECK (generation >= 1),
    requested_seq bigint NOT NULL CHECK (requested_seq > 0),
    accepted_seq bigint NOT NULL CHECK (accepted_seq >= requested_seq),
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber, attempt_ref),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, requested_seq)
        REFERENCES __SCHEMA__.billium_accounting_fact (tenant_id, installation_ref, seller_ref, environment, cursor_seq),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, accepted_seq)
        REFERENCES __SCHEMA__.billium_accounting_fact (tenant_id, installation_ref, seller_ref, environment, cursor_seq)
);
ALTER TABLE __SCHEMA__.billium_accounting_ack_receipt ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_accounting_ack_receipt FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_accounting_ack_receipt AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_accounting_ack_receipt AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_accounting_ack_receipt
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
GRANT SELECT,
    INSERT (subscriber, attempt_ref, owner_ref, generation, requested_seq, accepted_seq)
    ON __SCHEMA__.billium_accounting_ack_receipt TO billium_app;
