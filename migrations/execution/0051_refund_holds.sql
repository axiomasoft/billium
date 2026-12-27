SET LOCAL search_path = pg_catalog, pg_temp;

CREATE TABLE __SCHEMA__.billium_refund_hold (
    id text COLLATE "C" PRIMARY KEY CHECK (id ~ '^rhd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'),
    tenant_id __SCHEMA__.billium_tenant_id NOT NULL DEFAULT current_setting('billium.tenant_id'),
    installation_ref text NOT NULL DEFAULT current_setting('billium.installation_ref'),
    seller_ref text NOT NULL DEFAULT current_setting('billium.seller_ref'),
    environment text NOT NULL DEFAULT current_setting('billium.environment'),
    payment_id text COLLATE "C" NOT NULL,
    source_authority text NOT NULL,
    payment_ref text COLLATE "C" NOT NULL,
    operation_ref text COLLATE "C" NOT NULL,
    policy_version text NOT NULL,
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    requested_minor bigint NOT NULL CHECK (requested_minor > 0),
    target_json text NOT NULL CHECK (jsonb_typeof(target_json::jsonb) = 'object'),
    plan_json text NOT NULL CHECK (jsonb_typeof(plan_json::jsonb) = 'object'),
    request_payload text NOT NULL CHECK (jsonb_typeof(request_payload::jsonb) = 'object'),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'confirmed', 'declined')),
    evidence_ref text,
    created_at timestamptz NOT NULL,
    settled_at timestamptz,
    UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_authority, payment_ref, operation_ref),
    CHECK ((state = 'pending' AND settled_at IS NULL) OR (state IN ('confirmed', 'declined') AND settled_at IS NOT NULL)),
    FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, payment_id)
        REFERENCES __SCHEMA__.billium_observed_payment
        (tenant_id, installation_ref, seller_ref, environment, id)
);

CREATE INDEX billium_refund_hold_payment
    ON __SCHEMA__.billium_refund_hold
    (tenant_id, installation_ref, seller_ref, environment, payment_id, created_at, id);

ALTER TABLE __SCHEMA__.billium_refund_hold ENABLE ROW LEVEL SECURITY;
ALTER TABLE __SCHEMA__.billium_refund_hold FORCE ROW LEVEL SECURITY;
CREATE POLICY axg_tenant ON __SCHEMA__.billium_refund_hold AS RESTRICTIVE TO billium_app
    USING (tenant_id = (SELECT nullif(current_setting('billium.tenant_id', true), '')));
CREATE POLICY axg_scope_seller ON __SCHEMA__.billium_refund_hold AS PERMISSIVE TO billium_app
    USING (installation_ref = (SELECT nullif(current_setting('billium.installation_ref', true), ''))
       AND seller_ref = (SELECT nullif(current_setting('billium.seller_ref', true), ''))
       AND environment = (SELECT nullif(current_setting('billium.environment', true), '')));

CREATE FUNCTION __SCHEMA__.billium_guard_refund_hold_transition() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'billium.append_only' USING ERRCODE = '55000';
    END IF;
    IF OLD.state <> 'pending' THEN
        RAISE EXCEPTION 'billium.idempotency.conflict' USING ERRCODE = 'P0001';
    END IF;
    IF (NEW.id, NEW.tenant_id, NEW.installation_ref, NEW.seller_ref, NEW.environment,
        NEW.payment_id, NEW.source_authority, NEW.payment_ref, NEW.operation_ref,
        NEW.policy_version, NEW.currency, NEW.requested_minor, NEW.target_json,
        NEW.plan_json, NEW.request_payload, NEW.created_at)
       IS DISTINCT FROM
       (OLD.id, OLD.tenant_id, OLD.installation_ref, OLD.seller_ref, OLD.environment,
        OLD.payment_id, OLD.source_authority, OLD.payment_ref, OLD.operation_ref,
        OLD.policy_version, OLD.currency, OLD.requested_minor, OLD.target_json,
        OLD.plan_json, OLD.request_payload, OLD.created_at) THEN
        RAISE EXCEPTION 'billium.append_only' USING ERRCODE = '55000';
    END IF;
    IF NEW.state NOT IN ('confirmed', 'declined') THEN
        RAISE EXCEPTION 'billium.validation.invalid' USING ERRCODE = 'P0001';
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER guard_refund_hold_transition
    BEFORE UPDATE OR DELETE ON __SCHEMA__.billium_refund_hold
    FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_guard_refund_hold_transition();

GRANT SELECT ON __SCHEMA__.billium_refund_hold TO billium_app;
GRANT INSERT (id, payment_id, source_authority, payment_ref, operation_ref, policy_version,
    currency, requested_minor, target_json, plan_json, request_payload, state, created_at)
    ON __SCHEMA__.billium_refund_hold TO billium_app;
GRANT UPDATE (state, evidence_ref, settled_at)
    ON __SCHEMA__.billium_refund_hold TO billium_app;

-- Serialize positive allocations against active pending/confirmed refund holds under payment row lock.
CREATE OR REPLACE FUNCTION __SCHEMA__.billium_post_allocation() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    delta bigint := NEW.placed_minor - NEW.reversed_minor;
    debt __SCHEMA__.billium_obligation;
    payment __SCHEMA__.billium_observed_payment;
    intent __SCHEMA__.billium_settlement_intent;
    credit __SCHEMA__.billium_customer_credit;
    capacity bigint;
    pending_holds bigint := 0;
    confirmed_holds bigint := 0;
    line_allocated bigint := 0;
    line_held bigint := 0;
    invoice text;
BEGIN
    SELECT * INTO debt FROM __SCHEMA__.billium_obligation WHERE id = NEW.obligation_id FOR UPDATE;
    IF NOT FOUND OR (debt.billing_account_ref, debt.currency) IS DISTINCT FROM (NEW.billing_account_ref, NEW.currency) THEN
        RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001';
    END IF;
    SELECT i.id INTO invoice FROM __SCHEMA__.billium_invoice_line l JOIN __SCHEMA__.billium_invoice i ON i.id = l.invoice_id
        WHERE l.obligation_id = debt.id FOR UPDATE OF i;
    IF NEW.reverses_id IS NOT NULL AND EXISTS (SELECT FROM __SCHEMA__.billium_allocation WHERE reverses_id = NEW.reverses_id) THEN
        RAISE EXCEPTION 'billium.idempotency.conflict' USING ERRCODE = 'P0001';
    END IF;
    IF NEW.reverses_id IS NOT NULL AND NOT EXISTS (
        SELECT FROM __SCHEMA__.billium_allocation a WHERE a.id = NEW.reverses_id AND
        (a.obligation_id, a.payment_id, a.credit_id, a.placed_minor) IS NOT DISTINCT FROM
        (NEW.obligation_id, NEW.payment_id, NEW.credit_id, NEW.reversed_minor)
    ) THEN RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001'; END IF;
    IF NEW.payment_id IS NOT NULL THEN
        SELECT i.* INTO intent FROM __SCHEMA__.billium_settlement_intent i
            JOIN __SCHEMA__.billium_settlement_target t ON t.intent_id = i.id
            JOIN __SCHEMA__.billium_observed_payment p ON p.business_intent_ref = i.business_intent_ref
            WHERE p.id = NEW.payment_id AND p.parent_id IS NULL AND p.currency = NEW.currency AND t.obligation_id = debt.id
            FOR UPDATE OF i;
        IF NOT FOUND OR intent.status = 'closed_no_effect' THEN
            RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001';
        END IF;
        SELECT * INTO STRICT payment FROM __SCHEMA__.billium_observed_payment WHERE id = NEW.payment_id FOR UPDATE;
        SELECT coalesce(sum(CASE WHEN h.state = 'pending' THEN h.requested_minor ELSE 0 END), 0)::bigint,
               coalesce(sum(CASE WHEN h.state = 'confirmed' THEN h.requested_minor ELSE 0 END), 0)::bigint
          INTO pending_holds, confirmed_holds
          FROM __SCHEMA__.billium_refund_hold h
          WHERE h.payment_id = payment.id AND h.state IN ('pending', 'confirmed');
        SELECT r.captured_minor - greatest(r.refunded_minor, confirmed_holds) - pending_holds INTO capacity
            FROM __SCHEMA__.billium_payment_revision r
            WHERE r.payment_id = payment.id AND r.revision = payment.applied_revision AND r.mode = 'assign';
        IF delta > 0 AND (capacity IS NULL OR payment.held OR payment.allocated_minor > capacity OR
            EXISTS (SELECT FROM __SCHEMA__.billium_observed_payment WHERE parent_id = payment.id AND held) OR
            EXISTS (SELECT FROM __SCHEMA__.billium_pending_payment_observation WHERE source_authority = payment.source_authority AND operation_ref = payment.operation_ref)) THEN
            RAISE EXCEPTION 'billium.allocation.reallocation_required' USING ERRCODE = 'P0001';
        END IF;
        IF delta > 0 AND delta > capacity - payment.allocated_minor THEN
            RAISE EXCEPTION 'billium.allocation.exceeds_available' USING ERRCODE = 'P0001';
        END IF;
        IF delta < 0 AND NEW.cause <> 'refund' THEN
            SELECT coalesce(sum(a.placed_minor - a.reversed_minor), 0)::bigint
              INTO line_allocated
              FROM __SCHEMA__.billium_allocation a
              WHERE a.payment_id = payment.id
                AND a.obligation_id = debt.id
                AND a.cause <> 'refund';
            SELECT coalesce(sum((line->'share'->>'minor')::bigint), 0)::bigint
              INTO line_held
              FROM __SCHEMA__.billium_refund_hold h
              CROSS JOIN LATERAL jsonb_array_elements(h.plan_json::jsonb->'lines') AS line
              WHERE h.payment_id = payment.id
                AND h.state IN ('pending', 'confirmed')
                AND line->>'obligationRef' = debt.obligation_ref;
            IF line_held > 0 AND line_allocated + delta < line_held THEN
                RAISE EXCEPTION 'billium.allocation.reallocation_required' USING ERRCODE = 'P0001';
            END IF;
        END IF;
        UPDATE __SCHEMA__.billium_observed_payment SET allocated_minor = allocated_minor + delta WHERE id = payment.id;
        UPDATE __SCHEMA__.billium_settlement_intent SET status = 'applied', revision = revision + 1 WHERE id = intent.id AND status = 'open';
    ELSE
        SELECT * INTO credit FROM __SCHEMA__.billium_customer_credit WHERE id = NEW.credit_id FOR UPDATE;
        IF NOT FOUND OR (credit.billing_account_ref, credit.currency) IS DISTINCT FROM (NEW.billing_account_ref, NEW.currency)
            THEN RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001'; END IF;
        IF delta > credit.remaining_minor THEN RAISE EXCEPTION 'billium.allocation.exceeds_available' USING ERRCODE = 'P0001'; END IF;
        UPDATE __SCHEMA__.billium_customer_credit SET remaining_minor = remaining_minor - delta WHERE id = credit.id;
    END IF;
    IF delta > debt.open_minor THEN RAISE EXCEPTION 'billium.allocation.exceeds_open' USING ERRCODE = 'P0001'; END IF;
    UPDATE __SCHEMA__.billium_obligation SET allocated_minor = allocated_minor + delta, revision = revision + 1 WHERE id = debt.id;
    UPDATE __SCHEMA__.billium_invoice SET allocated_minor = allocated_minor + delta, revision = revision + 1,
        status = CASE WHEN status = 'draft' OR (status = 'uncollectible' AND delta < 0) THEN status
             ELSE __SCHEMA__.billium_collection_status(total_minor, credited_minor + allocated_minor + delta) END
        WHERE id = invoice;
    NEW.posted_seq := nextval('__SCHEMA__.billium_allocation_posting_order'::regclass);
    RETURN NEW;
END $$;
