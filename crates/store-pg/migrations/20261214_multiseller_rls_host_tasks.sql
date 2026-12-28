-- Billium-Rust Multi-Seller PG19 FORCE RLS, Empty-String-Safe GUC, Hash Profiles & Pull Host Tasks
-- Executed strictly as billium_migrator (table owner).
-- Runtime roles:
--   billium_app   : NOSUPERUSER NOBYPASSRLS (web traffic, strictly single-seller scoped via SET LOCAL)
--   billium_relay : installation-scoped outbox relay, request nonces, seller registry lookups

CREATE OR REPLACE FUNCTION billium_guc(setting_name text)
RETURNS text
LANGUAGE plpgsql
STABLE
AS $$
DECLARE
    val text;
BEGIN
    val := current_setting(setting_name, true);
    -- CRITICAL (Opus Round 2): after reset/txn end, custom GUCs return '' instead of NULL!
    IF val IS NULL OR val = '' THEN
        RAISE EXCEPTION 'billium_rls_missing_guc: % is unset or empty', setting_name
            USING ERRCODE = '42501';
    END IF;
    RETURN val;
END;
$$;

-- Installation-scoped seller registry & authority epoch (managed strictly via admin_keys plane)
CREATE TABLE IF NOT EXISTS billium_seller_registry (
    tenant_id           TEXT NOT NULL,
    installation_ref    TEXT NOT NULL,
    environment         TEXT NOT NULL,
    seller_ref          TEXT NOT NULL,
    status              TEXT NOT NULL CHECK (status IN ('importing', 'active', 'suspended')),
    authority_epoch     BIGINT NOT NULL DEFAULT 1 CHECK (authority_epoch >= 1),
    enabled_modules     JSONB NOT NULL DEFAULT '["platform","ledger"]'::jsonb,
    supported_units     JSONB NOT NULL DEFAULT '["credit"]'::jsonb,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref)
);

-- Gapless per-seller journal sequence (PG SEQUENCE has rollback gaps -> forbidden for completeness fence!)
CREATE TABLE IF NOT EXISTS billium_seller_counters (
    tenant_id           TEXT NOT NULL,
    installation_ref    TEXT NOT NULL,
    environment         TEXT NOT NULL,
    seller_ref          TEXT NOT NULL,
    last_journal_seq    BIGINT NOT NULL DEFAULT 0 CHECK (last_journal_seq >= 0),
    last_invoice_no     BIGINT NOT NULL DEFAULT 0 CHECK (last_invoice_no >= 0),
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref)
);

-- Replay protection nonce table (installation-scoped, accessed by auth middleware / billium_relay)
CREATE TABLE IF NOT EXISTS billium_request_nonces (
    kid         TEXT NOT NULL,
    nonce       TEXT NOT NULL,
    expires_at  TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (kid, nonce)
);

-- Bound expiry sweeps to a small index range instead of scanning active nonces.
CREATE INDEX IF NOT EXISTS ix_billium_request_nonces_expires
    ON billium_request_nonces (expires_at);

-- Immutable spec hash profile registry (2027-01 active vs 2027-01-legacy-39cf0ef4 verify_only)
CREATE TABLE IF NOT EXISTS billium_hash_profiles (
    profile_id  TEXT PRIMARY KEY,
    schema_hash TEXT NOT NULL UNIQUE,
    mode        TEXT NOT NULL CHECK (mode IN ('active', 'verify_only')),
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO billium_hash_profiles (profile_id, schema_hash, mode) VALUES
    ('2027-01',                 'sha256:df22020ea1cd1761b84d9260ba733483ecce9bc6c6fa293f36b7fdf6b32e4147', 'active'),
    ('2027-01-legacy-39cf0ef4', 'sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de', 'verify_only')
ON CONFLICT (profile_id) DO NOTHING;

-- Synthesized opaque receipt lookup supporting both active and legacy-39cf0ef4 profiles
CREATE TABLE IF NOT EXISTS billium_opaque_receipt_lookup (
    tenant_id        TEXT NOT NULL,
    installation_ref TEXT NOT NULL,
    environment      TEXT NOT NULL,
    seller_ref       TEXT NOT NULL,
    hash_profile     TEXT NOT NULL REFERENCES billium_hash_profiles(profile_id),
    opaque_digest    TEXT NOT NULL,
    schema_hash      TEXT NOT NULL,
    command_class    TEXT NOT NULL,
    command_key      TEXT NOT NULL,
    causation_ref    TEXT,
    target_table     TEXT NOT NULL,
    target_pk        TEXT NOT NULL,
    kid              TEXT NOT NULL,
    journal_seq      BIGINT NOT NULL CHECK (journal_seq >= 1),
    import_batch_id  TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, hash_profile, opaque_digest)
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_billium_receipt_command_key
    ON billium_opaque_receipt_lookup (tenant_id, installation_ref, environment, seller_ref, command_key);

CREATE INDEX IF NOT EXISTS ix_billium_receipt_causation
    ON billium_opaque_receipt_lookup (tenant_id, installation_ref, environment, seller_ref, causation_ref)
    WHERE causation_ref IS NOT NULL;

-- Seek to either end of a seller's event stream without sorting its history.
CREATE INDEX IF NOT EXISTS ix_billium_event_order
    ON billium_opaque_receipt_lookup (tenant_id, installation_ref, environment, seller_ref, causation_ref, journal_seq)
    WHERE command_class = 'events';

-- Pull-mode Host Tasks (eliminates PHP-FPM deadlock completely!)
CREATE TABLE IF NOT EXISTS billium_host_tasks (
    task_id           TEXT NOT NULL,
    tenant_id         TEXT NOT NULL,
    installation_ref  TEXT NOT NULL,
    environment       TEXT NOT NULL,
    seller_ref        TEXT NOT NULL,
    authority_epoch   BIGINT NOT NULL,
    kind              TEXT NOT NULL CHECK (kind IN ('dispatch_payment', 'render_document', 'fiscalize', 'deliver_edo')),
    causation_ref     TEXT NOT NULL,
    idempotency_key   TEXT NOT NULL,
    payload_json      JSONB NOT NULL,
    state             TEXT NOT NULL CHECK (state IN ('queued', 'leased', 'completed', 'failed', 'parked_stale_epoch')),
    lease_token       UUID,
    lease_expires_at  TIMESTAMPTZ,
    result_json       JSONB,
    journal_seq       BIGINT NOT NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, task_id)
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_billium_host_tasks_idem
    ON billium_host_tasks (tenant_id, installation_ref, environment, seller_ref, kind, idempotency_key);

CREATE INDEX IF NOT EXISTS ix_billium_host_tasks_pending
    ON billium_host_tasks (tenant_id, installation_ref, environment, seller_ref, authority_epoch, journal_seq, task_id)
    WHERE state IN ('queued', 'leased');

-- Corroboration unique index preventing double-settlement when BOTH outgoing_payments & incoming_observations are enabled
CREATE TABLE IF NOT EXISTS billium_payment_external_facts (
    tenant_id            TEXT NOT NULL,
    installation_ref     TEXT NOT NULL,
    environment          TEXT NOT NULL,
    seller_ref           TEXT NOT NULL,
    provider             TEXT NOT NULL,
    external_payment_ref TEXT NOT NULL,
    execution_id         TEXT,
    observation_ref      TEXT,
    corroborated_at      TIMESTAMPTZ,
    journal_seq          BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, provider, external_payment_ref)
);

-- Durable result and publication payload for each dynamic command.
CREATE TABLE IF NOT EXISTS billium_command_journal (
    tenant_id TEXT NOT NULL,
    installation_ref TEXT NOT NULL,
    environment TEXT NOT NULL,
    seller_ref TEXT NOT NULL,
    journal_seq BIGINT NOT NULL CHECK (journal_seq >= 1),
    command_key TEXT, -- registry lifecycle entries have no seller command key
    request_digest TEXT NOT NULL,
    result_json JSONB NOT NULL,
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, journal_seq),
    UNIQUE (tenant_id, installation_ref, environment, seller_ref, command_key)
);

-- Enforce one issued invoice per composite obligation, even across command keys.
CREATE TABLE IF NOT EXISTS billium_seller_obligations (
    tenant_id TEXT NOT NULL,
    installation_ref TEXT NOT NULL,
    environment TEXT NOT NULL,
    seller_ref TEXT NOT NULL,
    obligation_ref TEXT NOT NULL,
    record_json JSONB NOT NULL,
    journal_seq BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, obligation_ref)
);

CREATE TABLE IF NOT EXISTS billium_seller_invoices (
    tenant_id TEXT NOT NULL,
    installation_ref TEXT NOT NULL,
    environment TEXT NOT NULL,
    seller_ref TEXT NOT NULL,
    invoice_ref TEXT NOT NULL,
    obligation_ref TEXT NOT NULL,
    invoice_no BIGINT,
    status TEXT NOT NULL CHECK (status IN ('draft','issued')),
    draft_json JSONB NOT NULL,
    issue_json JSONB,
    journal_seq BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, installation_ref, environment, seller_ref, invoice_ref),
    UNIQUE (tenant_id, installation_ref, environment, seller_ref, invoice_no),
    UNIQUE (tenant_id, installation_ref, environment, seller_ref, obligation_ref),
    FOREIGN KEY (tenant_id, installation_ref, environment, seller_ref, obligation_ref)
        REFERENCES billium_seller_obligations,
    CHECK ((status = 'issued') = (invoice_no IS NOT NULL AND issue_json IS NOT NULL))
);

-- Enable + FORCE RLS on all seller-scoped tables (identical USING + WITH CHECK shape)
DO $$
DECLARE
    tbl text;
BEGIN
    FOREACH tbl IN ARRAY ARRAY[
        'billium_seller_registry',
        'billium_seller_counters',
        'billium_opaque_receipt_lookup',
        'billium_host_tasks',
        'billium_seller_obligations',
        'billium_seller_invoices',
        'billium_command_journal',
        'billium_payment_external_facts'
    ]
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', tbl);
        EXECUTE format('DROP POLICY IF EXISTS axg_tenant ON %I', tbl);
        EXECUTE format($p$
            CREATE POLICY axg_tenant ON %I AS RESTRICTIVE
            FOR ALL TO billium_app
            USING (tenant_id = (SELECT billium_guc('app.tenant_id')))
            WITH CHECK (tenant_id = (SELECT billium_guc('app.tenant_id')))
        $p$, tbl);
        EXECUTE format('DROP POLICY IF EXISTS p_seller_isolation ON %I', tbl);
        EXECUTE format($p$
            CREATE POLICY p_seller_isolation ON %I
            FOR ALL TO billium_app
            USING (
                tenant_id        = (SELECT billium_guc('app.tenant_id'))
                AND installation_ref = (SELECT billium_guc('app.installation_ref'))
                AND environment      = (SELECT billium_guc('app.environment'))
                AND seller_ref       = (SELECT billium_guc('app.seller_ref'))
            )
            WITH CHECK (
                tenant_id        = (SELECT billium_guc('app.tenant_id'))
                AND installation_ref = (SELECT billium_guc('app.installation_ref'))
                AND environment      = (SELECT billium_guc('app.environment'))
                AND seller_ref       = (SELECT billium_guc('app.seller_ref'))
            )
        $p$, tbl);
    END LOOP;
END;
$$;

-- SELECT FOR SHARE requires UPDATE privilege on at least one column.
GRANT SELECT, UPDATE (updated_at) ON billium_seller_registry TO billium_app;
GRANT SELECT, UPDATE ON billium_seller_counters TO billium_app;
GRANT SELECT, INSERT, UPDATE ON billium_seller_invoices TO billium_app;
GRANT SELECT, INSERT ON billium_seller_obligations, billium_command_journal, billium_opaque_receipt_lookup TO billium_app;
GRANT SELECT, INSERT, UPDATE ON billium_host_tasks, billium_payment_external_facts TO billium_app;
GRANT SELECT ON billium_hash_profiles TO billium_app;
GRANT SELECT, INSERT, DELETE ON billium_request_nonces TO billium_relay;

-- These installation-wide tables have no seller coordinate. Keep nonce
-- custody exclusive to the relay and profile discovery read-only for the app.
ALTER TABLE billium_request_nonces ENABLE ROW LEVEL SECURITY;
ALTER TABLE billium_request_nonces FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_nonce_relay ON billium_request_nonces;
CREATE POLICY p_nonce_relay ON billium_request_nonces TO billium_relay
    USING (true) WITH CHECK (true);

ALTER TABLE billium_hash_profiles ENABLE ROW LEVEL SECURITY;
ALTER TABLE billium_hash_profiles FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS p_profile_read ON billium_hash_profiles;
CREATE POLICY p_profile_read ON billium_hash_profiles FOR SELECT TO billium_app, CURRENT_USER USING (true);
DROP POLICY IF EXISTS p_profile_seed ON billium_hash_profiles;
CREATE POLICY p_profile_seed ON billium_hash_profiles FOR INSERT TO CURRENT_USER WITH CHECK (true);
GRANT INSERT ON billium_command_journal TO billium_relay;
GRANT SELECT, INSERT, UPDATE ON billium_seller_registry, billium_seller_counters TO billium_relay;

-- The administration and nonce pool is separate from application traffic.
DO $$
DECLARE
    tbl text;
BEGIN
    FOREACH tbl IN ARRAY ARRAY['billium_seller_registry', 'billium_seller_counters', 'billium_command_journal']
    LOOP
        EXECUTE format('DROP POLICY IF EXISTS p_registry_admin ON %I', tbl);
        EXECUTE format($p$
            CREATE POLICY p_registry_admin ON %I FOR ALL TO billium_relay
            USING (
                tenant_id = (SELECT billium_guc('app.tenant_id'))
                AND installation_ref = (SELECT billium_guc('app.installation_ref'))
                AND environment = (SELECT billium_guc('app.environment'))
                AND seller_ref = (SELECT billium_guc('app.seller_ref'))
            )
            WITH CHECK (
                tenant_id = (SELECT billium_guc('app.tenant_id'))
                AND installation_ref = (SELECT billium_guc('app.installation_ref'))
                AND environment = (SELECT billium_guc('app.environment'))
                AND seller_ref = (SELECT billium_guc('app.seller_ref'))
            )
        $p$, tbl);
    END LOOP;
END;
$$;

-- Park outstanding work in the same commit that changes its authority.
GRANT SELECT, UPDATE (state, updated_at) ON billium_host_tasks TO billium_relay;
DROP POLICY IF EXISTS p_park_epoch ON billium_host_tasks;
CREATE POLICY p_park_epoch ON billium_host_tasks FOR ALL TO billium_relay
USING (
    tenant_id = (SELECT billium_guc('app.tenant_id'))
    AND installation_ref = (SELECT billium_guc('app.installation_ref'))
    AND environment = (SELECT billium_guc('app.environment'))
    AND seller_ref = (SELECT billium_guc('app.seller_ref'))
)
WITH CHECK (
    tenant_id = (SELECT billium_guc('app.tenant_id'))
    AND installation_ref = (SELECT billium_guc('app.installation_ref'))
    AND environment = (SELECT billium_guc('app.environment'))
    AND seller_ref = (SELECT billium_guc('app.seller_ref'))
    AND state = 'parked_stale_epoch'
);
