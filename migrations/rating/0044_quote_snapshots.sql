ALTER TABLE __SCHEMA__.billium_idempotency_receipt
    DROP CONSTRAINT billium_receipt_session_kind,
    ADD CONSTRAINT billium_receipt_session_kind CHECK (
        (session_epoch IS NOT NULL) = (outcome = 'accepted' AND command_kind NOT IN (
            'platform.module.transition', 'platform.authority.route',
            'usage.fact_submit', 'usage.completeness.record.v1', 'usage.finality.register',
            'usage.aggregate.freeze.v1', 'rating.price_version.publish.v1', 'rating.book.v1',
            'execution.callback_custody', 'platform.history.apply', 'platform.history.resume',
            'rating.tax_policy.publish.v1',
            'rating.quote.draft.v1', 'rating.quote.accept.v1', 'rating.quote.book.v1'
        ))
    );

CREATE TABLE __SCHEMA__.billium_rating_quote (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^qte_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    billing_account_ref text COLLATE "C" NOT NULL CHECK (octet_length(billing_account_ref) BETWEEN 1 AND 200),
    source_revision text COLLATE "C" NOT NULL CHECK (octet_length(source_revision) BETWEEN 1 AND 200),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    revision_digest text NOT NULL CHECK (revision_digest ~ '^sha256:[0-9a-f]{64}$'),
    state text NOT NULL CHECK (state IN ('DRAFT', 'ACCEPTED', 'BOOKED')),
    expires_at timestamptz NOT NULL,
    accepted_at timestamptz,
    booked_at timestamptz,
    charge_id text COLLATE "C" CHECK (charge_id IS NULL OR charge_id ~ '^chg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    snapshot_body text NOT NULL CHECK (
        (jsonb_typeof(snapshot_body::jsonb) = 'object'
         AND snapshot_body::jsonb->>'quote_id' = id
         AND snapshot_body::jsonb->>'revision_digest' = revision_digest) IS TRUE
    ),
    CHECK (
        (state = 'DRAFT' AND accepted_at IS NULL AND booked_at IS NULL AND charge_id IS NULL)
        OR (state = 'ACCEPTED' AND accepted_at IS NOT NULL AND booked_at IS NULL AND charge_id IS NULL)
        OR (state = 'BOOKED' AND accepted_at IS NOT NULL AND booked_at IS NOT NULL AND charge_id IS NOT NULL)
    ),
    UNIQUE (tenant_id, installation_ref, seller_ref, environment, id)
);

GRANT SELECT,
    INSERT (id, billing_account_ref, source_revision, currency, revision_digest, state, expires_at, snapshot_body),
    UPDATE (state, accepted_at, booked_at, charge_id)
    ON __SCHEMA__.billium_rating_quote TO billium_app;
ALTER TABLE __SCHEMA__.billium_rating_quote ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_rating_quote FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_rating_quote AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_rating_quote AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));

CREATE TABLE __SCHEMA__.billium_rating_booked_charge (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^chg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    quote_id text COLLATE "C" NOT NULL,
    revision_digest text NOT NULL CHECK (revision_digest ~ '^sha256:[0-9a-f]{64}$'),
    receipt_id text COLLATE "C" NOT NULL UNIQUE,
    total_minor bigint NOT NULL,
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    body text NOT NULL CHECK (
        (jsonb_typeof(body::jsonb) = 'object'
         AND body::jsonb->>'charge_id' = id
         AND body::jsonb->>'quote_id' = quote_id
         AND body::jsonb->>'revision_digest' = revision_digest) IS TRUE
    ),
    UNIQUE (tenant_id, installation_ref, seller_ref, environment, quote_id),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, quote_id)
        REFERENCES __SCHEMA__.billium_rating_quote (tenant_id, installation_ref, seller_ref, environment, id),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id)
        REFERENCES __SCHEMA__.billium_idempotency_receipt (tenant_id, installation_ref, seller_ref, environment, id)
);

GRANT SELECT, INSERT (id, quote_id, revision_digest, receipt_id, total_minor, currency, body)
    ON __SCHEMA__.billium_rating_booked_charge TO billium_app;
ALTER TABLE __SCHEMA__.billium_rating_booked_charge ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_rating_booked_charge FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_rating_booked_charge AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_rating_booked_charge AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));
CREATE TRIGGER append_only BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_rating_booked_charge
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_append_only();
