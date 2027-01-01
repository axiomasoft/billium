-- Canonical declarative PostgreSQL 19 schema for axiomasoft/billium-rust
-- Synchronized with migrations/manifest.json (52 steps, owned_prefixes: ["billium_"]).
-- Do not edit by hand; regenerate from migrations/pg19/0001..0052.

--
-- PostgreSQL database dump
--

\restrict 2GePvhMhenYxKGH6YDAs32sfu2Deg9yMaP9LljSobOwHldpg9xexdwHXWnrakQ8

-- Dumped from database version 19.0
-- Dumped by pg_dump version 19.0

SET statement_timeout = 0;
SET lock_timeout = 0;
SET idle_in_transaction_session_timeout = 0;
SET transaction_timeout = 0;
SET client_encoding = 'UTF8';
SET standard_conforming_strings = on;
SELECT pg_catalog.set_config('search_path', '', false);
SET check_function_bodies = false;
SET xmloption = content;
SET client_min_messages = warning;
SET row_security = off;

--
-- Name: billing_public; Type: SCHEMA; Schema: -; Owner: -
--

CREATE SCHEMA billing_public;


--
-- Name: billium_ledger_snapshot; Type: DOMAIN; Schema: billing_public; Owner: -
--

CREATE DOMAIN billing_public.billium_ledger_snapshot AS text
	CONSTRAINT billium_ledger_snapshot_check CHECK (((jsonb_typeof((VALUE)::jsonb) = 'object'::text) AND (octet_length(VALUE) <= 65536) AND (((VALUE)::jsonb)::text !~* '"(password|secret|token|authorization|card_?number|pan|cvv2?|cvc2?|api_?key|access_?token|refresh_?token|client_?secret|provider_?token|card_?cvv)"[[:space:]]*:'::text)));


--
-- Name: billium_tenant_id; Type: DOMAIN; Schema: billing_public; Owner: -
--

CREATE DOMAIN billing_public.billium_tenant_id AS text COLLATE pg_catalog."C"
	CONSTRAINT billium_tenant_id_check CHECK ((VALUE ~ '^ten_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text));


--
-- Name: billium_append_money_commit(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_append_money_commit() RETURNS trigger
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    INSERT INTO billing_public.billium_money_commit_log
        (receipt_id, tenant_id, installation_ref, seller_ref, environment, kind, session_epoch)
    VALUES (NEW.id, NEW.tenant_id, NEW.installation_ref, NEW.seller_ref, NEW.environment, NEW.command_kind, NEW.session_epoch);
    RETURN NULL;
END $$;


--
-- Name: billium_append_only(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_append_only() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'billing_public'
    AS $$
BEGIN
    RAISE EXCEPTION 'billium: % is append-only (% refused)', TG_TABLE_NAME, TG_OP USING ERRCODE = '55000';
END $$;


--
-- Name: billium_collection_status(bigint, bigint); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_collection_status(gross bigint, settled bigint) RETURNS text
    LANGUAGE sql IMMUTABLE STRICT
    AS $$
    SELECT CASE WHEN settled=gross THEN 'paid' WHEN settled>0 THEN 'partially_paid' ELSE 'issued' END
$$;


--
-- Name: billium_financial_session_guard(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_financial_session_guard() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'billing_public'
    AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.state <> 'recovery' OR NEW.activation_certificate_ref IS NOT NULL OR NEW.sealed_at IS NOT NULL
           OR NEW.epoch <> coalesce((SELECT max(s.epoch) FROM billing_public.billium_financial_session s WHERE s.tenant_id = NEW.tenant_id AND s.installation_ref=NEW.installation_ref),0)+1
        THEN RAISE EXCEPTION 'billium: a new epoch opens in recovery and requires activation' USING ERRCODE='55000'; END IF;
        RETURN NEW;
    END IF;
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'billium: financial sessions are never deleted' USING ERRCODE = '55000';
    END IF;
    IF (NEW.id, NEW.tenant_id, NEW.installation_ref, NEW.epoch, NEW.external_owner_session_ref, NEW.deployment_generation,
        NEW.external_attachment_generation, NEW.authority_epoch, NEW.created_at)
       IS DISTINCT FROM
       (OLD.id, OLD.tenant_id, OLD.installation_ref, OLD.epoch, OLD.external_owner_session_ref, OLD.deployment_generation,
        OLD.external_attachment_generation, OLD.authority_epoch, OLD.created_at)
       OR (OLD.activation_certificate_ref IS NOT NULL AND NEW.activation_certificate_ref IS DISTINCT FROM OLD.activation_certificate_ref)
       OR (OLD.sealed_at IS NOT NULL AND NEW.sealed_at IS DISTINCT FROM OLD.sealed_at) THEN
        RAISE EXCEPTION 'billium: financial session identity is immutable' USING ERRCODE = '55000';
    END IF;
    IF NEW.state IS DISTINCT FROM OLD.state AND NOT (
           (OLD.state = 'recovery' AND NEW.state = 'active')
        OR (OLD.state = 'active' AND NEW.state IN ('sealing', 'sealed', 'recovery'))
        OR (OLD.state = 'sealing' AND NEW.state IN ('sealed', 'recovery'))
    ) THEN
        RAISE EXCEPTION 'billium: financial session % -> % is not a transition', OLD.state, NEW.state USING ERRCODE = '55000';
    END IF;
    IF NEW.state = 'active' AND OLD.state = 'recovery' AND EXISTS (
        SELECT 1 FROM billing_public.billium_financial_session s
        WHERE s.tenant_id = NEW.tenant_id AND s.installation_ref = NEW.installation_ref AND s.epoch > NEW.epoch
    ) THEN
        RAISE EXCEPTION 'billium: only the latest epoch may be activated' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;


--
-- Name: billium_freeze_invoice(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_freeze_invoice() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        IF NEW.status<>'draft' OR NEW.revision<>1 OR NEW.credited_minor<>0 THEN
            RAISE EXCEPTION 'billium.invoice.transition_invalid' USING ERRCODE='55000';
        END IF;
    ELSIF NEW.revision <= OLD.revision THEN
        RAISE EXCEPTION 'billium.invoice.frozen' USING ERRCODE='55000';
    ELSIF OLD.status <> 'draft' THEN
        IF (NEW.total_minor,NEW.tax_minor,NEW.issued_at) IS DISTINCT FROM
           (OLD.total_minor,OLD.tax_minor,OLD.issued_at) OR NEW.credited_minor < OLD.credited_minor OR NOT (
             (NEW.status='uncollectible' AND OLD.status IN ('issued','partially_paid','uncollectible')
                AND NEW.credited_minor=OLD.credited_minor AND NEW.allocated_minor<=OLD.allocated_minor)
             OR ((NEW.allocated_minor,NEW.credited_minor) IS DISTINCT FROM (OLD.allocated_minor,OLD.credited_minor)
                AND NEW.status=billing_public.billium_collection_status(NEW.total_minor,NEW.allocated_minor+NEW.credited_minor))
        ) THEN
            RAISE EXCEPTION 'billium.invoice.frozen' USING ERRCODE='55000';
        END IF;
    ELSIF NEW.credited_minor<>0 OR NEW.revision<>OLD.revision+1 OR
        (NEW.status<>'draft' AND NOT (
            NEW.status=CASE WHEN NEW.allocated_minor=0 THEN 'issued' ELSE
                billing_public.billium_collection_status(NEW.total_minor,NEW.allocated_minor) END
            AND EXISTS (SELECT FROM billing_public.billium_invoice_line l WHERE l.invoice_id=OLD.id
                GROUP BY l.invoice_id HAVING sum(l.amount_minor)=NEW.total_minor AND sum(l.tax_minor)=NEW.tax_minor)
        )) THEN
        RAISE EXCEPTION 'billium.invoice.transition_invalid' USING ERRCODE='55000';
    END IF;
    RETURN NEW;
END $$;


--
-- Name: billium_guard_event_prune(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_guard_event_prune() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    IF current_user <> 'billium_app'
       OR current_setting('billium.outbox_prune', true) IS DISTINCT FROM 'on'
       OR OLD.tx_id >= pg_snapshot_xmin(pg_current_snapshot())
       OR EXISTS (SELECT FROM billing_public.billium_outbox_delivery d
                  WHERE d.event_id = OLD.id AND d.status <> 'delivered') THEN
        RAISE EXCEPTION 'billium: event deletion requires a safe prefix prune' USING ERRCODE = '55000';
    END IF;
    RETURN OLD;
END $$;


--
-- Name: billium_guard_refund_hold_transition(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_guard_refund_hold_transition() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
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


--
-- Name: billium_index_opaque_receipt(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_index_opaque_receipt() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    INSERT INTO billing_public.billium_opaque_receipt_lookup
        SELECT * FROM billing_public.billium_opaque_receipt_source WHERE receipt_id = NEW.id
        ON CONFLICT (receipt_id) DO NOTHING;
    RETURN NULL;
END $$;


--
-- Name: billium_module_state_guard(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_module_state_guard() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'billing_public'
    AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'billium: module state is never deleted' USING ERRCODE = '55000';
    END IF;
    IF (NEW.id, NEW.tenant_id, NEW.installation_ref, NEW.module_id) IS DISTINCT FROM (OLD.id, OLD.tenant_id, OLD.installation_ref, OLD.module_id)
       OR NEW.generation <> OLD.generation + 1
       OR NEW.last_transition_ref IS NULL
       OR NEW.last_transition_ref IS NOT DISTINCT FROM OLD.last_transition_ref THEN
        RAISE EXCEPTION 'billium: a module change is one transition with the next generation' USING ERRCODE = '55000';
    END IF;
    IF NEW.state IS DISTINCT FROM OLD.state AND NOT (
           (OLD.state = 'accepting' AND NEW.state = 'draining')
        OR (OLD.state = 'draining' AND NEW.state IN ('recovery_only', 'accepting'))
        OR (OLD.state = 'recovery_only' AND NEW.state = 'retired')
    ) THEN
        RAISE EXCEPTION 'billium: module % -> % is not a lifecycle step', OLD.state, NEW.state USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;


--
-- Name: billium_parse_utc_iso8601(text); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_parse_utc_iso8601(raw text) RETURNS timestamp with time zone
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $_$
    SELECT CASE
        WHEN raw ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,6})?Z$'
        THEN pg_catalog.timezone('UTC', pg_catalog.rtrim(raw, 'Z')::timestamp)
    END
$_$;


--
-- Name: billium_post_allocation(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_post_allocation() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
DECLARE
    delta bigint := NEW.placed_minor - NEW.reversed_minor;
    debt billing_public.billium_obligation;
    payment billing_public.billium_observed_payment;
    intent billing_public.billium_settlement_intent;
    credit billing_public.billium_customer_credit;
    capacity bigint;
    pending_holds bigint := 0;
    confirmed_holds bigint := 0;
    line_allocated bigint := 0;
    line_held bigint := 0;
    invoice text;
BEGIN
    SELECT * INTO debt FROM billing_public.billium_obligation WHERE id = NEW.obligation_id FOR UPDATE;
    IF NOT FOUND OR (debt.billing_account_ref, debt.currency) IS DISTINCT FROM (NEW.billing_account_ref, NEW.currency) THEN
        RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001';
    END IF;
    SELECT i.id INTO invoice FROM billing_public.billium_invoice_line l JOIN billing_public.billium_invoice i ON i.id = l.invoice_id
        WHERE l.obligation_id = debt.id FOR UPDATE OF i;
    IF NEW.reverses_id IS NOT NULL AND EXISTS (SELECT FROM billing_public.billium_allocation WHERE reverses_id = NEW.reverses_id) THEN
        RAISE EXCEPTION 'billium.idempotency.conflict' USING ERRCODE = 'P0001';
    END IF;
    IF NEW.reverses_id IS NOT NULL AND NOT EXISTS (
        SELECT FROM billing_public.billium_allocation a WHERE a.id = NEW.reverses_id AND
        (a.obligation_id, a.payment_id, a.credit_id, a.placed_minor) IS NOT DISTINCT FROM
        (NEW.obligation_id, NEW.payment_id, NEW.credit_id, NEW.reversed_minor)
    ) THEN RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001'; END IF;
    IF NEW.payment_id IS NOT NULL THEN
        SELECT i.* INTO intent FROM billing_public.billium_settlement_intent i
            JOIN billing_public.billium_settlement_target t ON t.intent_id = i.id
            JOIN billing_public.billium_observed_payment p ON p.business_intent_ref = i.business_intent_ref
            WHERE p.id = NEW.payment_id AND p.parent_id IS NULL AND p.currency = NEW.currency AND t.obligation_id = debt.id
            FOR UPDATE OF i;
        IF NOT FOUND OR intent.status = 'closed_no_effect' THEN
            RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001';
        END IF;
        SELECT * INTO STRICT payment FROM billing_public.billium_observed_payment WHERE id = NEW.payment_id FOR UPDATE;
        SELECT coalesce(sum(CASE WHEN h.state = 'pending' THEN h.requested_minor ELSE 0 END), 0)::bigint,
               coalesce(sum(CASE WHEN h.state = 'confirmed' THEN h.requested_minor ELSE 0 END), 0)::bigint
          INTO pending_holds, confirmed_holds
          FROM billing_public.billium_refund_hold h
          WHERE h.payment_id = payment.id AND h.state IN ('pending', 'confirmed');
        SELECT r.captured_minor - greatest(r.refunded_minor, confirmed_holds) - pending_holds INTO capacity
            FROM billing_public.billium_payment_revision r
            WHERE r.payment_id = payment.id AND r.revision = payment.applied_revision AND r.mode = 'assign';
        IF delta > 0 AND (capacity IS NULL OR payment.held OR payment.allocated_minor > capacity OR
            EXISTS (SELECT FROM billing_public.billium_observed_payment WHERE parent_id = payment.id AND held) OR
            EXISTS (SELECT FROM billing_public.billium_pending_payment_observation WHERE source_authority = payment.source_authority AND operation_ref = payment.operation_ref)) THEN
            RAISE EXCEPTION 'billium.allocation.reallocation_required' USING ERRCODE = 'P0001';
        END IF;
        IF delta > 0 AND delta > capacity - payment.allocated_minor THEN
            RAISE EXCEPTION 'billium.allocation.exceeds_available' USING ERRCODE = 'P0001';
        END IF;
        IF delta < 0 AND NEW.cause <> 'refund' THEN
            SELECT coalesce(sum(a.placed_minor - a.reversed_minor), 0)::bigint
              INTO line_allocated
              FROM billing_public.billium_allocation a
              WHERE a.payment_id = payment.id
                AND a.obligation_id = debt.id
                AND a.cause <> 'refund';
            SELECT coalesce(sum((line->'share'->>'minor')::bigint), 0)::bigint
              INTO line_held
              FROM billing_public.billium_refund_hold h
              CROSS JOIN LATERAL jsonb_array_elements(h.plan_json::jsonb->'lines') AS line
              WHERE h.payment_id = payment.id
                AND h.state IN ('pending', 'confirmed')
                AND line->>'obligationRef' = debt.obligation_ref;
            IF line_held > 0 AND line_allocated + delta < line_held THEN
                RAISE EXCEPTION 'billium.allocation.reallocation_required' USING ERRCODE = 'P0001';
            END IF;
        END IF;
        UPDATE billing_public.billium_observed_payment SET allocated_minor = allocated_minor + delta WHERE id = payment.id;
        UPDATE billing_public.billium_settlement_intent SET status = 'applied', revision = revision + 1 WHERE id = intent.id AND status = 'open';
    ELSE
        SELECT * INTO credit FROM billing_public.billium_customer_credit WHERE id = NEW.credit_id FOR UPDATE;
        IF NOT FOUND OR (credit.billing_account_ref, credit.currency) IS DISTINCT FROM (NEW.billing_account_ref, NEW.currency)
            THEN RAISE EXCEPTION 'billium.reference.unknown' USING ERRCODE = 'P0001'; END IF;
        IF delta > credit.remaining_minor THEN RAISE EXCEPTION 'billium.allocation.exceeds_available' USING ERRCODE = 'P0001'; END IF;
        UPDATE billing_public.billium_customer_credit SET remaining_minor = remaining_minor - delta WHERE id = credit.id;
    END IF;
    IF delta > debt.open_minor THEN RAISE EXCEPTION 'billium.allocation.exceeds_open' USING ERRCODE = 'P0001'; END IF;
    UPDATE billing_public.billium_obligation SET allocated_minor = allocated_minor + delta, revision = revision + 1 WHERE id = debt.id;
    UPDATE billing_public.billium_invoice SET allocated_minor = allocated_minor + delta, revision = revision + 1,
        status = CASE WHEN status = 'draft' OR (status = 'uncollectible' AND delta < 0) THEN status
             ELSE billing_public.billium_collection_status(total_minor, credited_minor + allocated_minor + delta) END
        WHERE id = invoice;
    NEW.posted_seq := nextval('billing_public.billium_allocation_posting_order'::regclass);
    RETURN NEW;
END $$;


--
-- Name: billium_receipt_guard(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_receipt_guard() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    IF TG_OP = 'DELETE' OR OLD.outcome <> 'in_progress' OR NEW.outcome = 'in_progress'
       OR (NEW.id, NEW.tenant_id, NEW.installation_ref, NEW.seller_ref, NEW.environment,
           NEW.command_kind, NEW.command_key, NEW.digest, NEW.created_at) IS DISTINCT FROM
          (OLD.id, OLD.tenant_id, OLD.installation_ref, OLD.seller_ref, OLD.environment,
           OLD.command_kind, OLD.command_key, OLD.digest, OLD.created_at) THEN
        RAISE EXCEPTION 'billium: completed receipt and identity are immutable' USING ERRCODE = '55000';
    END IF;
    IF NEW.session_epoch IS NOT NULL AND NOT EXISTS (
        SELECT FROM billing_public.billium_financial_session s
         WHERE s.tenant_id = NEW.tenant_id AND s.installation_ref = NEW.installation_ref
           AND s.epoch = NEW.session_epoch AND s.state = 'active' FOR SHARE
    ) THEN
        RAISE EXCEPTION 'billium: money commit requires an admitted session' USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
END $$;


--
-- Name: billium_require_draft_line(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_require_draft_line() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM billing_public.billium_invoice WHERE id = NEW.invoice_id AND status = 'draft' FOR UPDATE) THEN
        RAISE EXCEPTION 'billium.invoice.frozen' USING ERRCODE = '55000';
    END IF;
    RETURN NEW;
END $$;


--
-- Name: billium_track_pending_payment(); Type: FUNCTION; Schema: billing_public; Owner: -
--

CREATE FUNCTION billing_public.billium_track_pending_payment() RETURNS trigger
    LANGUAGE plpgsql
    SET search_path TO 'pg_catalog', 'pg_temp'
    AS $$
BEGIN
    IF NEW.status IN ('parked_gap','parked_dependency') THEN
        INSERT INTO billing_public.billium_pending_payment_observation
            VALUES (NEW.id,NEW.tenant_id,NEW.installation_ref,NEW.seller_ref,NEW.environment,NEW.source_authority,
                    coalesce(NEW.payload::jsonb->>'originalPaymentRef',NEW.operation_ref))
            ON CONFLICT (id) DO NOTHING;
    ELSE
        DELETE FROM billing_public.billium_pending_payment_observation WHERE id=NEW.id;
    END IF;
    RETURN NULL;
END $$;


SET default_tablespace = '';

SET default_table_access_method = heap;

--
-- Name: billium_accounting_ack; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_accounting_ack (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    subscriber text NOT NULL COLLATE pg_catalog."C",
    through_seq bigint NOT NULL,
    owner_ref text,
    generation bigint,
    CONSTRAINT billium_accounting_ack_generation_check CHECK (((generation IS NULL) OR (generation >= 1))),
    CONSTRAINT billium_accounting_ack_owner_generation_pair CHECK (((owner_ref IS NULL) = (generation IS NULL))),
    CONSTRAINT billium_accounting_ack_owner_ref_check CHECK (((owner_ref IS NULL) OR ((octet_length(owner_ref) >= 1) AND (octet_length(owner_ref) <= 200)))),
    CONSTRAINT billium_accounting_ack_subscriber_check CHECK (((octet_length(subscriber) >= 1) AND (octet_length(subscriber) <= 200))),
    CONSTRAINT billium_accounting_ack_through_seq_check CHECK ((through_seq > 0))
);

ALTER TABLE ONLY billing_public.billium_accounting_ack FORCE ROW LEVEL SECURITY;


--
-- Name: billium_accounting_ack_admission; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_accounting_ack_admission (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    subscriber text NOT NULL COLLATE pg_catalog."C",
    state text DEFAULT 'frozen'::text NOT NULL,
    generation bigint DEFAULT 0 NOT NULL,
    owner_ref text,
    previous_owner_ref text,
    last_operation_ref text NOT NULL COLLATE pg_catalog."C",
    updated_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT billium_accounting_ack_admission_check CHECK (((state = 'active'::text) = (owner_ref IS NOT NULL))),
    CONSTRAINT billium_accounting_ack_admission_check1 CHECK (((state <> 'active'::text) OR (generation >= 1))),
    CONSTRAINT billium_accounting_ack_admission_generation_check CHECK ((generation >= 0)),
    CONSTRAINT billium_accounting_ack_admission_last_operation_ref_check CHECK (((octet_length(last_operation_ref) >= 1) AND (octet_length(last_operation_ref) <= 200))),
    CONSTRAINT billium_accounting_ack_admission_owner_ref_check CHECK (((owner_ref IS NULL) OR ((octet_length(owner_ref) >= 1) AND (octet_length(owner_ref) <= 200)))),
    CONSTRAINT billium_accounting_ack_admission_previous_owner_ref_check CHECK (((previous_owner_ref IS NULL) OR ((octet_length(previous_owner_ref) >= 1) AND (octet_length(previous_owner_ref) <= 200)))),
    CONSTRAINT billium_accounting_ack_admission_state_check CHECK ((state = ANY (ARRAY['frozen'::text, 'active'::text]))),
    CONSTRAINT billium_accounting_ack_admission_subscriber_check CHECK (((octet_length(subscriber) >= 1) AND (octet_length(subscriber) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_accounting_ack_admission FORCE ROW LEVEL SECURITY;


--
-- Name: billium_accounting_ack_receipt; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_accounting_ack_receipt (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    subscriber text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    owner_ref text NOT NULL,
    generation bigint NOT NULL,
    requested_seq bigint NOT NULL,
    accepted_seq bigint NOT NULL,
    recorded_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT billium_accounting_ack_receipt_attempt_ref_check CHECK (((octet_length(attempt_ref) >= 1) AND (octet_length(attempt_ref) <= 200))),
    CONSTRAINT billium_accounting_ack_receipt_check CHECK ((accepted_seq >= requested_seq)),
    CONSTRAINT billium_accounting_ack_receipt_generation_check CHECK ((generation >= 1)),
    CONSTRAINT billium_accounting_ack_receipt_owner_ref_check CHECK (((octet_length(owner_ref) >= 1) AND (octet_length(owner_ref) <= 200))),
    CONSTRAINT billium_accounting_ack_receipt_requested_seq_check CHECK ((requested_seq > 0)),
    CONSTRAINT billium_accounting_ack_receipt_subscriber_check CHECK (((octet_length(subscriber) >= 1) AND (octet_length(subscriber) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_accounting_ack_receipt FORCE ROW LEVEL SECURITY;


--
-- Name: billium_accounting_ack_transition; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_accounting_ack_transition (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    subscriber text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    action text NOT NULL,
    expected_generation bigint NOT NULL,
    next_generation bigint NOT NULL,
    resulting_state text NOT NULL,
    previous_owner_ref text,
    owner_ref text,
    request_digest text NOT NULL,
    recorded_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT billium_accounting_ack_transition_action_check CHECK ((action = ANY (ARRAY['open_closed'::text, 'freeze'::text, 'assign'::text]))),
    CONSTRAINT billium_accounting_ack_transition_check CHECK (((resulting_state = 'active'::text) = (owner_ref IS NOT NULL))),
    CONSTRAINT billium_accounting_ack_transition_check1 CHECK ((((action = 'open_closed'::text) AND (expected_generation = 0) AND (next_generation = 0) AND (resulting_state = 'frozen'::text) AND (owner_ref IS NULL) AND (previous_owner_ref IS NULL)) OR ((action = 'freeze'::text) AND (next_generation = expected_generation) AND (resulting_state = 'frozen'::text) AND (owner_ref IS NULL)) OR ((action = 'assign'::text) AND (next_generation = (expected_generation + 1)) AND (resulting_state = 'active'::text) AND (owner_ref IS NOT NULL)))),
    CONSTRAINT billium_accounting_ack_transition_expected_generation_check CHECK ((expected_generation >= 0)),
    CONSTRAINT billium_accounting_ack_transition_next_generation_check CHECK ((next_generation >= 0)),
    CONSTRAINT billium_accounting_ack_transition_operation_ref_check CHECK (((octet_length(operation_ref) >= 1) AND (octet_length(operation_ref) <= 200))),
    CONSTRAINT billium_accounting_ack_transition_owner_ref_check CHECK (((owner_ref IS NULL) OR ((octet_length(owner_ref) >= 1) AND (octet_length(owner_ref) <= 200)))),
    CONSTRAINT billium_accounting_ack_transition_previous_owner_ref_check CHECK (((previous_owner_ref IS NULL) OR ((octet_length(previous_owner_ref) >= 1) AND (octet_length(previous_owner_ref) <= 200)))),
    CONSTRAINT billium_accounting_ack_transition_request_digest_check CHECK ((request_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_accounting_ack_transition_resulting_state_check CHECK ((resulting_state = ANY (ARRAY['frozen'::text, 'active'::text]))),
    CONSTRAINT billium_accounting_ack_transition_subscriber_check CHECK (((octet_length(subscriber) >= 1) AND (octet_length(subscriber) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_accounting_ack_transition FORCE ROW LEVEL SECURITY;


--
-- Name: billium_accounting_fact; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_accounting_fact (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    id text NOT NULL COLLATE pg_catalog."C",
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    event_id text NOT NULL COLLATE pg_catalog."C",
    cursor_seq bigint NOT NULL,
    fact_type text NOT NULL,
    aggregate_ref text NOT NULL COLLATE pg_catalog."C",
    source_fact_ref text NOT NULL COLLATE pg_catalog."C",
    original_fact_ref text COLLATE pg_catalog."C",
    digest text NOT NULL,
    economic_sha256 text NOT NULL,
    envelope bytea NOT NULL,
    CONSTRAINT billium_accounting_fact_cursor_seq_check CHECK ((cursor_seq > 0)),
    CONSTRAINT billium_accounting_fact_digest_check CHECK ((digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_accounting_fact_economic_sha256_check CHECK ((economic_sha256 ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_accounting_fact_event_id_check CHECK ((event_id ~ '^evt_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_accounting_fact_id_check CHECK ((id ~ '^fct_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_accounting_fact_source_fact_ref_check CHECK ((source_fact_ref ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_accounting_fact FORCE ROW LEVEL SECURITY;


--
-- Name: billium_allocation; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_allocation (
    id text NOT NULL COLLATE pg_catalog."C",
    part integer NOT NULL,
    posted_seq bigint NOT NULL,
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    entry_ref text NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    obligation_id text NOT NULL COLLATE pg_catalog."C",
    payment_id text COLLATE pg_catalog."C",
    credit_id text COLLATE pg_catalog."C",
    reverses_id text COLLATE pg_catalog."C",
    placed_minor bigint NOT NULL,
    reversed_minor bigint NOT NULL,
    cause text NOT NULL,
    occurred_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_allocation_check CHECK ((num_nonnulls(payment_id, credit_id) = 1)),
    CONSTRAINT billium_allocation_check1 CHECK (
CASE
    WHEN (reverses_id IS NULL) THEN ((reversed_minor = 0) AND (placed_minor > 0))
    ELSE (reversed_minor > placed_minor)
END),
    CONSTRAINT billium_allocation_id_check CHECK ((id ~ '^alc_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_allocation_part_check CHECK ((part >= 0)),
    CONSTRAINT billium_allocation_placed_minor_check CHECK ((placed_minor >= 0)),
    CONSTRAINT billium_allocation_reversed_minor_check CHECK ((reversed_minor >= 0))
);

ALTER TABLE ONLY billing_public.billium_allocation FORCE ROW LEVEL SECURITY;


--
-- Name: billium_allocation_posting_order; Type: SEQUENCE; Schema: billing_public; Owner: -
--

CREATE SEQUENCE billing_public.billium_allocation_posting_order
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: billium_authority_cutover; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_authority_cutover (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    source_epoch bigint NOT NULL,
    phase text NOT NULL,
    plan_digest text NOT NULL,
    freeze_digest text NOT NULL,
    retirement_digest text,
    certificate_digest text,
    recorded_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    CONSTRAINT billium_authority_cutover_certificate_digest_check CHECK ((certificate_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_authority_cutover_check CHECK (((phase = 'activate'::text) = (retirement_digest IS NOT NULL))),
    CONSTRAINT billium_authority_cutover_check1 CHECK (((phase = 'activate'::text) = (certificate_digest IS NOT NULL))),
    CONSTRAINT billium_authority_cutover_environment_check CHECK ((environment = ANY (ARRAY['live'::text, 'test'::text]))),
    CONSTRAINT billium_authority_cutover_freeze_digest_check CHECK ((freeze_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_authority_cutover_phase_check CHECK ((phase = ANY (ARRAY['seal'::text, 'activate'::text]))),
    CONSTRAINT billium_authority_cutover_plan_digest_check CHECK ((plan_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_authority_cutover_retirement_digest_check CHECK ((retirement_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_authority_cutover FORCE ROW LEVEL SECURITY;


--
-- Name: billium_authority_route; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_authority_route (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    owner_namespace text DEFAULT current_setting('billium.intent_owner_namespace'::text) NOT NULL,
    executor_ref text NOT NULL,
    routing_epoch bigint NOT NULL,
    previous_executor_ref text,
    CONSTRAINT billium_authority_route_environment_check CHECK ((environment = ANY (ARRAY['live'::text, 'test'::text]))),
    CONSTRAINT billium_authority_route_executor_ref_check CHECK (((octet_length(executor_ref) >= 1) AND (octet_length(executor_ref) <= 200))),
    CONSTRAINT billium_authority_route_id_check CHECK ((id ~ '^rte_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_authority_route_owner_namespace_check CHECK (((octet_length(owner_namespace) >= 1) AND (octet_length(owner_namespace) <= 200))),
    CONSTRAINT billium_authority_route_routing_epoch_check CHECK ((routing_epoch >= 1))
);

ALTER TABLE ONLY billing_public.billium_authority_route FORCE ROW LEVEL SECURITY;


--
-- Name: billium_balance_checkpoint; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_balance_checkpoint (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    currency text NOT NULL,
    ar_delta bigint NOT NULL,
    cash_delta bigint NOT NULL,
    exposure_delta bigint NOT NULL,
    open_ar bigint NOT NULL,
    unapplied_cash bigint NOT NULL,
    open_exposure bigint NOT NULL,
    cursor_seq bigint NOT NULL,
    CONSTRAINT billium_balance_checkpoint_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_balance_checkpoint_cursor_seq_check CHECK ((cursor_seq > 0))
);

ALTER TABLE ONLY billing_public.billium_balance_checkpoint FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_authorization; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_authorization (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    consent_ref text NOT NULL COLLATE pg_catalog."C",
    obligation_ref text NOT NULL COLLATE pg_catalog."C",
    intent_ref text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    guard_revision bigint NOT NULL,
    issued_at timestamp with time zone NOT NULL,
    currency text NOT NULL,
    amount_minor bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_collection_authorization_amount_minor_check CHECK ((amount_minor > 0)),
    CONSTRAINT billium_collection_authorization_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_authorization_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_collection_authorization_guard_revision_check CHECK ((guard_revision > 0)),
    CONSTRAINT billium_collection_authorization_id_check CHECK ((id ~ '^cau_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_authorization FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_charge; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_charge (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    case_id text NOT NULL COLLATE pg_catalog."C",
    completed boolean DEFAULT false NOT NULL,
    CONSTRAINT billium_collection_charge_id_check CHECK ((id ~ '^cau_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_charge FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_consent_binding; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_consent_binding (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    consent_ref text NOT NULL COLLATE pg_catalog."C",
    consent_version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_collection_consent_binding_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_consent_binding_body_check1 CHECK ((((body)::jsonb ->> 'paymentMethodRef'::text) !~* '([0-9][ -]?){13}|(^|[^0-9A-Za-z_])(cvv2?|cvc2?|pan)[[:space:]]*[:=]'::text)),
    CONSTRAINT billium_collection_consent_binding_body_check2 CHECK ((((body)::jsonb ->> 'evidenceRef'::text) !~* '([0-9][ -]?){13}|(^|[^0-9A-Za-z_])(cvv2?|cvc2?|pan)[[:space:]]*[:=]'::text)),
    CONSTRAINT billium_collection_consent_binding_consent_version_check CHECK ((consent_version > 0)),
    CONSTRAINT billium_collection_consent_binding_id_check CHECK ((id ~ '^cns_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_consent_binding FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_consent_guard; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_consent_guard (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    consent_ref text NOT NULL COLLATE pg_catalog."C",
    active_version bigint NOT NULL,
    revision bigint DEFAULT 1 NOT NULL,
    source_revision bigint NOT NULL,
    cancellation_generation bigint CONSTRAINT billium_collection_consent_gua_cancellation_generation_not_null NOT NULL,
    tombstoned boolean DEFAULT false NOT NULL,
    CONSTRAINT billium_collection_consent_guard_active_version_check CHECK ((active_version > 0)),
    CONSTRAINT billium_collection_consent_guard_cancellation_generation_check CHECK ((cancellation_generation >= 0)),
    CONSTRAINT billium_collection_consent_guard_id_check CHECK ((id ~ '^cgd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_collection_consent_guard_revision_check CHECK ((revision > 0)),
    CONSTRAINT billium_collection_consent_guard_source_revision_check CHECK ((source_revision >= 0))
);

ALTER TABLE ONLY billing_public.billium_collection_consent_guard FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_dispatch_permit; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_dispatch_permit (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    authorization_ref text NOT NULL COLLATE pg_catalog."C",
    request_digest text NOT NULL,
    CONSTRAINT billium_collection_dispatch_permit_id_check CHECK ((id ~ '^prm_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_collection_dispatch_permit_request_digest_check CHECK ((request_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_dunning_case; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_dunning_case (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    obligation_ref text NOT NULL COLLATE pg_catalog."C",
    policy_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    emitted_signals text[] DEFAULT '{}'::text[] NOT NULL,
    CONSTRAINT billium_collection_dunning_case_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_dunning_case_id_check CHECK ((id ~ '^dnc_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_dunning_case FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_dunning_policy; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_dunning_policy (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    policy_ref text NOT NULL COLLATE pg_catalog."C",
    version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_collection_dunning_policy_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_dunning_policy_id_check CHECK ((id ~ '^dpl_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_collection_dunning_policy_version_check CHECK ((version > 0))
);

ALTER TABLE ONLY billing_public.billium_collection_dunning_policy FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_guard_tombstone; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_guard_tombstone (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    consent_ref text NOT NULL COLLATE pg_catalog."C",
    guard_revision bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_collection_guard_tombstone_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_guard_tombstone_guard_revision_check CHECK ((guard_revision > 0)),
    CONSTRAINT billium_collection_guard_tombstone_id_check CHECK ((id ~ '^tmb_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_guard_tombstone FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_recurring_owner; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_recurring_owner (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    agreement_ref text NOT NULL COLLATE pg_catalog."C",
    component_ref text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_collection_recurring_owner_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_recurring_owner_id_check CHECK ((id ~ '^rco_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_recurring_owner FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_refund_route; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_refund_route (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    reservation_ref text NOT NULL COLLATE pg_catalog."C",
    authorization_ref text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_collection_refund_route_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_refund_route_id_check CHECK ((id ~ '^rfr_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_collection_refund_route FORCE ROW LEVEL SECURITY;


--
-- Name: billium_collection_step; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_collection_step (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    case_id text NOT NULL COLLATE pg_catalog."C",
    step_no integer NOT NULL,
    message text NOT NULL,
    lease_id text NOT NULL COLLATE pg_catalog."C",
    lease_until timestamp with time zone NOT NULL,
    delivered_at timestamp with time zone,
    CONSTRAINT billium_collection_step_id_check CHECK ((id ~ '^ntf_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_collection_step_lease_id_check CHECK ((lease_id ~ '^cmd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_collection_step_message_check CHECK ((jsonb_typeof((message)::jsonb) = 'object'::text)),
    CONSTRAINT billium_collection_step_step_no_check CHECK (((step_no >= 1) AND (step_no <= 100)))
);

ALTER TABLE ONLY billing_public.billium_collection_step FORCE ROW LEVEL SECURITY;


--
-- Name: billium_customer_credit; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_customer_credit (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    credit_ref text NOT NULL,
    source_ref text NOT NULL,
    currency text NOT NULL,
    amount_minor bigint NOT NULL,
    remaining_minor bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    CONSTRAINT billium_customer_credit_amount_minor_check CHECK ((amount_minor > 0)),
    CONSTRAINT billium_customer_credit_check CHECK (((remaining_minor >= 0) AND (remaining_minor <= amount_minor))),
    CONSTRAINT billium_customer_credit_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_customer_credit_id_check CHECK ((id ~ '^crd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_customer_credit FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_delivery; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_delivery (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    request_id text NOT NULL COLLATE pg_catalog."C",
    channel text NOT NULL COLLATE pg_catalog."C",
    queued_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_document_delivery_channel_check CHECK (((octet_length(channel) >= 1) AND (octet_length(channel) <= 200))),
    CONSTRAINT billium_document_delivery_id_check CHECK ((id ~ '^dly_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_delivery FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_delivery_history; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_delivery_history (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    attempt_id text NOT NULL COLLATE pg_catalog."C",
    version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_document_delivery_history_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_delivery_history_id_check CHECK ((id ~ '^dst_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_delivery_history_version_check CHECK ((version > 1))
);

ALTER TABLE ONLY billing_public.billium_document_delivery_history FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_finalization; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_finalization (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    profile_ref text NOT NULL COLLATE pg_catalog."C",
    profile_version bigint NOT NULL,
    approved_snapshot_digest text NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_document_finalization_approved_snapshot_digest_check CHECK ((approved_snapshot_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_document_finalization_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_finalization_id_check CHECK ((id ~ '^fin_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_finalization FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_legal; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_legal (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billium_legal_doc_id bigint NOT NULL,
    document_type text NOT NULL,
    economic_ref text NOT NULL COLLATE pg_catalog."C",
    document_revision bigint NOT NULL,
    original_legal_document_ref text COLLATE pg_catalog."C",
    finalization_id text NOT NULL COLLATE pg_catalog."C",
    approved_snapshot_digest text NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    legal_number text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_document_legal_billium_legal_doc_id_check CHECK ((billium_legal_doc_id > 0)),
    CONSTRAINT billium_document_legal_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_legal_check CHECK (((document_type = 'invoice'::text) OR (original_legal_document_ref IS NOT NULL))),
    CONSTRAINT billium_document_legal_check1 CHECK ((id IS DISTINCT FROM original_legal_document_ref)),
    CONSTRAINT billium_document_legal_document_revision_check CHECK ((document_revision > 0)),
    CONSTRAINT billium_document_legal_document_type_check CHECK ((document_type = ANY (ARRAY['invoice'::text, 'credit_note'::text, 'correction'::text, 'act'::text, 'upd'::text]))),
    CONSTRAINT billium_document_legal_economic_ref_check CHECK (((octet_length(economic_ref) >= 1) AND (octet_length(economic_ref) <= 200))),
    CONSTRAINT billium_document_legal_id_check CHECK ((id ~ '^doc_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_legal FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_number_journal; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_number_journal (
    document_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    series_ref text NOT NULL COLLATE pg_catalog."C",
    period_key text NOT NULL COLLATE pg_catalog."C",
    sequence_number bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_document_number_journal_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_number_journal_sequence_number_check CHECK ((sequence_number > 0))
);

ALTER TABLE ONLY billing_public.billium_document_number_journal FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_profile; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_profile (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    profile_ref text NOT NULL COLLATE pg_catalog."C",
    version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_document_profile_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_profile_id_check CHECK ((id ~ '^dpr_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_profile_profile_ref_check CHECK ((profile_ref ~ '^dpr_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_profile_version_check CHECK ((version > 0))
);

ALTER TABLE ONLY billing_public.billium_document_profile FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_render_blob; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_render_blob (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    request_id text NOT NULL COLLATE pg_catalog."C",
    output_digest text NOT NULL,
    content_type text NOT NULL,
    byte_size bigint NOT NULL,
    attached_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_document_render_blob_byte_size_check CHECK ((byte_size > 0)),
    CONSTRAINT billium_document_render_blob_content_type_check CHECK (((octet_length(content_type) >= 1) AND (octet_length(content_type) <= 200))),
    CONSTRAINT billium_document_render_blob_id_check CHECK ((id ~ '^blb_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_render_blob_output_digest_check CHECK ((output_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_render_blob FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_render_diagnostic; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_render_diagnostic (
    request_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_document_render_diagnostic_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text))
);

ALTER TABLE ONLY billing_public.billium_document_render_diagnostic FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_render_request; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_render_request (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    document_id text NOT NULL COLLATE pg_catalog."C",
    render_key_digest text NOT NULL,
    template_id text NOT NULL COLLATE pg_catalog."C",
    locale text NOT NULL COLLATE pg_catalog."C",
    requested_at timestamp with time zone NOT NULL,
    body text NOT NULL,
    request_order bigint NOT NULL,
    CONSTRAINT billium_document_render_request_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_render_request_id_check CHECK ((id ~ '^rnd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_render_request_render_key_digest_check CHECK ((render_key_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_render_request FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_render_request_request_order_seq; Type: SEQUENCE; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_render_request ALTER COLUMN request_order ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME billing_public.billium_document_render_request_request_order_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);


--
-- Name: billium_document_replacement; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_replacement (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    original_id text NOT NULL COLLATE pg_catalog."C",
    replacement_id text NOT NULL COLLATE pg_catalog."C",
    reason text NOT NULL,
    recorded_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_document_replacement_check CHECK ((original_id <> replacement_id)),
    CONSTRAINT billium_document_replacement_reason_check CHECK (((octet_length(reason) >= 1) AND (octet_length(reason) <= 1000)))
);

ALTER TABLE ONLY billing_public.billium_document_replacement FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_series; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_series (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    series_ref text NOT NULL COLLATE pg_catalog."C",
    period_key text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    next_number bigint DEFAULT 1 NOT NULL,
    CONSTRAINT billium_document_series_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_series_id_check CHECK ((id ~ '^ser_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_series_next_number_check CHECK ((next_number > 0)),
    CONSTRAINT billium_document_series_period_key_check CHECK ((period_key ~ '^(NONE|[0-9]{4}(-((0[1-9])|(1[0-2])))?)$'::text)),
    CONSTRAINT billium_document_series_series_ref_check CHECK ((series_ref ~ '^ser_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_document_series FORCE ROW LEVEL SECURITY;


--
-- Name: billium_document_storage; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_document_storage (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    request_id text NOT NULL COLLATE pg_catalog."C",
    status text NOT NULL,
    pinned_until timestamp with time zone,
    body text NOT NULL,
    diagnostics text NOT NULL,
    CONSTRAINT billium_document_storage_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_storage_diagnostics_check CHECK ((jsonb_typeof((diagnostics)::jsonb) = 'object'::text)),
    CONSTRAINT billium_document_storage_id_check CHECK ((id ~ '^blb_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_document_storage_status_check CHECK ((status = ANY (ARRAY['uploading'::text, 'uploaded'::text, 'orphaned'::text, 'attached'::text, 'deleting'::text, 'deleted'::text])))
);

ALTER TABLE ONLY billing_public.billium_document_storage FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_attempt; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_attempt (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    reservation_ref text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    action text NOT NULL,
    requested_minor bigint NOT NULL,
    outcome text,
    started_at timestamp with time zone,
    request_deadline timestamp with time zone,
    replay_deadline timestamp with time zone,
    retry_at timestamp with time zone,
    last_replay_ref text COLLATE pg_catalog."C",
    last_review_ref text COLLATE pg_catalog."C",
    actual_minor bigint,
    CONSTRAINT billium_execution_attempt_action_check CHECK ((action = ANY (ARRAY['execute'::text, 'authorize'::text, 'capture'::text, 'void'::text, 'refund'::text, 'cancel'::text]))),
    CONSTRAINT billium_execution_attempt_actual_minor_check CHECK ((actual_minor > 0)),
    CONSTRAINT billium_execution_attempt_check CHECK (((started_at IS NULL) = (request_deadline IS NULL))),
    CONSTRAINT billium_execution_attempt_check1 CHECK ((started_at <= request_deadline)),
    CONSTRAINT billium_execution_attempt_id_check CHECK ((id ~ '^att_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_execution_attempt_outcome_check CHECK ((outcome = ANY (ARRAY['confirmed'::text, 'declined'::text]))),
    CONSTRAINT billium_execution_attempt_requested_minor_check CHECK ((requested_minor > 0))
);

ALTER TABLE ONLY billing_public.billium_execution_attempt FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_callback_material; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_callback_material (
    evidence_ref text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    root_ref text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    provider_revision bigint NOT NULL,
    operation_revision bigint NOT NULL,
    source_lineage text NOT NULL,
    source_sequence bigint,
    material text NOT NULL,
    payload text NOT NULL,
    CONSTRAINT billium_execution_callback_material_operation_revision_check CHECK ((operation_revision > 0)),
    CONSTRAINT billium_execution_callback_material_provider_revision_check CHECK ((provider_revision > 0)),
    CONSTRAINT billium_execution_callback_material_source_sequence_check CHECK ((source_sequence > 0))
);

ALTER TABLE ONLY billing_public.billium_execution_callback_material FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_callback_quarantine; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_callback_quarantine (
    evidence_ref text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    provider_event_id text CONSTRAINT billium_execution_callback_quarantin_provider_event_id_not_null NOT NULL COLLATE pg_catalog."C",
    operation_ref text COLLATE pg_catalog."C",
    attempt_ref text COLLATE pg_catalog."C",
    reason text NOT NULL,
    detail text DEFAULT ''::text NOT NULL,
    recorded_at timestamp with time zone NOT NULL
);

ALTER TABLE ONLY billing_public.billium_execution_callback_quarantine FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_capacity; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_capacity (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    revision_ref text NOT NULL COLLATE pg_catalog."C",
    currency text NOT NULL,
    ceiling_minor bigint NOT NULL,
    held_minor bigint DEFAULT 0 NOT NULL,
    financial_hold boolean DEFAULT false NOT NULL,
    CONSTRAINT billium_execution_capacity_ceiling_minor_check CHECK ((ceiling_minor >= 0)),
    CONSTRAINT billium_execution_capacity_check CHECK (((held_minor >= 0) AND (held_minor <= ceiling_minor))),
    CONSTRAINT billium_execution_capacity_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_execution_capacity_id_check CHECK ((id ~ '^cap_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_capacity FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_cash_effect; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_cash_effect (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    driver_ref text NOT NULL,
    account_ref text NOT NULL,
    stable_effect_id text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    evidence_ref text NOT NULL COLLATE pg_catalog."C",
    actual_minor bigint NOT NULL,
    currency text NOT NULL,
    observation text NOT NULL,
    CONSTRAINT billium_execution_cash_effect_actual_minor_check CHECK ((actual_minor > 0)),
    CONSTRAINT billium_execution_cash_effect_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_execution_cash_effect_id_check CHECK ((id ~ '^fct_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_execution_cash_effect_observation_check CHECK ((((observation)::jsonb ->> 'schema'::text) = ANY (ARRAY['payment.observation.v1'::text, 'payment.effect.outcome.v1'::text])))
);

ALTER TABLE ONLY billing_public.billium_execution_cash_effect FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_hold_resolution; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_hold_resolution (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    resolution_ref text NOT NULL COLLATE pg_catalog."C",
    request text NOT NULL,
    payload text NOT NULL
);

ALTER TABLE ONLY billing_public.billium_execution_hold_resolution FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_invoice_binding; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_invoice_binding (
    reservation_ref text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    invoice_id text NOT NULL COLLATE pg_catalog."C",
    invoice_ref text NOT NULL,
    payment_method text NOT NULL,
    deadline timestamp with time zone NOT NULL,
    late_policy text NOT NULL,
    allow_partial_settlement boolean DEFAULT false CONSTRAINT billium_execution_invoice_bin_allow_partial_settlement_not_null NOT NULL,
    CONSTRAINT billium_execution_invoice_binding_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_execution_invoice_binding_late_policy_check CHECK ((late_policy = ANY (ARRAY['settlement_review'::text, 'allow_started_before_deadline'::text])))
);

ALTER TABLE ONLY billing_public.billium_execution_invoice_binding FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_merchant_revision; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_merchant_revision (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    revision_ref text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_execution_merchant_revision_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_execution_merchant_revision_id_check CHECK ((id ~ '^mer_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_merchant_revision FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_original_replay; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_original_replay (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    review_ref text NOT NULL COLLATE pg_catalog."C",
    approval_ref text NOT NULL COLLATE pg_catalog."C",
    grant_body text NOT NULL,
    CONSTRAINT billium_execution_original_replay_id_check CHECK ((id ~ '^rpl_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_original_replay FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_provider_evidence; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_provider_evidence (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    revision_ref text NOT NULL COLLATE pg_catalog."C",
    provider_event_id text NOT NULL COLLATE pg_catalog."C",
    secure_payload_ref text NOT NULL,
    payload_digest text NOT NULL,
    received_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_execution_provider_evidence_id_check CHECK ((id ~ '^evd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_execution_provider_evidence_payload_digest_check CHECK ((payload_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_provider_evidence FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_recon_page; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_recon_page (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    archive_ref text NOT NULL COLLATE pg_catalog."C",
    page_body text NOT NULL,
    review_body text NOT NULL,
    CONSTRAINT billium_execution_recon_page_id_check CHECK ((id ~ '^rev_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_recon_page FORCE ROW LEVEL SECURITY;


--
-- Name: billium_execution_reservation; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_execution_reservation (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    revision_ref text NOT NULL COLLATE pg_catalog."C",
    source_context text NOT NULL COLLATE pg_catalog."C",
    intent_ref text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_execution_reservation_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_execution_reservation_id_check CHECK ((id ~ '^exe_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_execution_reservation FORCE ROW LEVEL SECURITY;


--
-- Name: billium_feed_bootstrap_lease; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_feed_bootstrap_lease (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    subscription_id text NOT NULL COLLATE pg_catalog."C",
    command_key text NOT NULL COLLATE pg_catalog."C",
    base_tx_id xid8 NOT NULL,
    base_ordinal bigint NOT NULL,
    snapshot_digest text NOT NULL,
    bootstrap text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    acknowledged_at timestamp with time zone,
    CONSTRAINT billium_feed_bootstrap_lease_base_ordinal_check CHECK ((base_ordinal >= 0)),
    CONSTRAINT billium_feed_bootstrap_lease_bootstrap_check CHECK ((jsonb_typeof((bootstrap)::jsonb) = 'object'::text)),
    CONSTRAINT billium_feed_bootstrap_lease_command_key_check CHECK (((octet_length(command_key) >= 1) AND (octet_length(command_key) <= 200))),
    CONSTRAINT billium_feed_bootstrap_lease_id_check CHECK ((id ~ '^lse_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_feed_bootstrap_lease_snapshot_digest_check CHECK ((snapshot_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_feed_bootstrap_lease FORCE ROW LEVEL SECURITY;


--
-- Name: billium_feed_command_lease; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_feed_command_lease (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    lease_key text NOT NULL,
    installation_ref text NOT NULL,
    seller_ref text NOT NULL,
    environment text NOT NULL,
    lease_token text,
    lease_epoch bigint DEFAULT 1 NOT NULL,
    owner_ref text,
    acquired_at timestamp with time zone DEFAULT clock_timestamp() NOT NULL,
    lease_until timestamp with time zone NOT NULL,
    CONSTRAINT billium_feed_command_lease_environment_check CHECK ((environment = ANY (ARRAY['test'::text, 'live'::text]))),
    CONSTRAINT billium_feed_command_lease_id_check CHECK ((id ~ '^lse_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_feed_command_lease_installation_ref_check CHECK (((installation_ref <> ''::text) AND (length(installation_ref) <= 200))),
    CONSTRAINT billium_feed_command_lease_lease_epoch_check CHECK ((lease_epoch >= 1)),
    CONSTRAINT billium_feed_command_lease_lease_key_check CHECK ((lease_key ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_feed_command_lease_lease_token_check CHECK (((lease_token IS NULL) OR (length(lease_token) = 48))),
    CONSTRAINT billium_feed_command_lease_owner_ref_check CHECK (((owner_ref IS NULL) OR ((owner_ref <> ''::text) AND (length(owner_ref) <= 200)))),
    CONSTRAINT billium_feed_command_lease_seller_ref_check CHECK (((seller_ref <> ''::text) AND (length(seller_ref) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_feed_command_lease FORCE ROW LEVEL SECURITY;


--
-- Name: billium_feed_partition; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_feed_partition (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    observation_scope text DEFAULT current_setting('billium.observation_scope'::text) NOT NULL,
    channel text NOT NULL,
    source_authority text NOT NULL,
    source_lineage text NOT NULL,
    partition_ref text NOT NULL,
    accounted_sequence bigint DEFAULT 0 NOT NULL,
    custody_sequence bigint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_feed_partition_accounted_sequence_check CHECK ((accounted_sequence >= 0)),
    CONSTRAINT billium_feed_partition_check CHECK ((custody_sequence >= accounted_sequence)),
    CONSTRAINT billium_feed_partition_id_check CHECK ((id ~ '^prt_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_feed_partition FORCE ROW LEVEL SECURITY;


--
-- Name: billium_feed_subscription; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_feed_subscription (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    command_key text NOT NULL COLLATE pg_catalog."C",
    selection_digest text NOT NULL,
    selection text NOT NULL,
    source_keys text[] NOT NULL,
    replay_only boolean NOT NULL,
    CONSTRAINT billium_feed_subscription_command_key_check CHECK (((octet_length(command_key) >= 1) AND (octet_length(command_key) <= 200))),
    CONSTRAINT billium_feed_subscription_id_check CHECK ((id ~ '^sub_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_feed_subscription_selection_check CHECK ((jsonb_typeof((selection)::jsonb) = 'object'::text)),
    CONSTRAINT billium_feed_subscription_selection_digest_check CHECK ((selection_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_feed_subscription FORCE ROW LEVEL SECURITY;


--
-- Name: billium_financial_session; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_financial_session (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text NOT NULL,
    epoch bigint NOT NULL,
    external_owner_session_ref text NOT NULL,
    deployment_generation bigint NOT NULL,
    external_attachment_generation bigint CONSTRAINT billium_financial_session_external_attachment_generati_not_null NOT NULL,
    authority_epoch bigint NOT NULL,
    state text NOT NULL,
    activation_certificate_ref text,
    sealed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT billium_financial_session_activation_certificate_ref_check CHECK (((activation_certificate_ref IS NULL) OR ((activation_certificate_ref <> ''::text) AND (length(activation_certificate_ref) <= 200)))),
    CONSTRAINT billium_financial_session_authority_epoch_check CHECK ((authority_epoch >= 1)),
    CONSTRAINT billium_financial_session_certified CHECK (((state = 'recovery'::text) OR (activation_certificate_ref IS NOT NULL))),
    CONSTRAINT billium_financial_session_deployment_generation_check CHECK ((deployment_generation >= 1)),
    CONSTRAINT billium_financial_session_epoch_check CHECK ((epoch >= 1)),
    CONSTRAINT billium_financial_session_external_attachment_generation_check CHECK ((external_attachment_generation >= 1)),
    CONSTRAINT billium_financial_session_external_owner_session_ref_check CHECK (((external_owner_session_ref <> ''::text) AND (length(external_owner_session_ref) <= 200))),
    CONSTRAINT billium_financial_session_id_check CHECK ((id ~ '^ses_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_financial_session_installation_ref_check CHECK (((installation_ref <> ''::text) AND (length(installation_ref) <= 200))),
    CONSTRAINT billium_financial_session_sealed CHECK (((state = 'sealed'::text) = (sealed_at IS NOT NULL))),
    CONSTRAINT billium_financial_session_state_check CHECK ((state = ANY (ARRAY['recovery'::text, 'active'::text, 'sealing'::text, 'sealed'::text])))
);

ALTER TABLE ONLY billing_public.billium_financial_session FORCE ROW LEVEL SECURITY;


--
-- Name: billium_fiscal_evidence; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_fiscal_evidence (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    intent_ref text NOT NULL COLLATE pg_catalog."C",
    evidence_kind text NOT NULL,
    archive_ref text COLLATE pg_catalog."C",
    recorded_at timestamp with time zone NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_fiscal_evidence_evidence_kind_check CHECK ((evidence_kind = ANY (ARRAY['register_response'::text, 'lookup_response'::text, 'callback'::text, 'transport_failure'::text]))),
    CONSTRAINT billium_fiscal_evidence_id_check CHECK ((id ~ '^fev_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_fiscal_evidence FORCE ROW LEVEL SECURITY;


--
-- Name: billium_fiscal_intent; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_fiscal_intent (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    correction_revision bigint NOT NULL,
    external_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    outcome text DEFAULT '{"state":"prepared"}'::text NOT NULL,
    state text GENERATED ALWAYS AS (((outcome)::jsonb ->> 'state'::text)) STORED NOT NULL,
    next_lookup_at timestamp with time zone,
    claim_ref text COLLATE pg_catalog."C",
    lookup_attempts integer DEFAULT 0 NOT NULL,
    CONSTRAINT billium_fiscal_intent_check CHECK (((next_lookup_at IS NOT NULL) = (state = ANY (ARRAY['submitted'::text, 'unknown'::text])))),
    CONSTRAINT billium_fiscal_intent_correction_revision_check CHECK (((correction_revision >= 0) AND (correction_revision <= '4294967295'::bigint))),
    CONSTRAINT billium_fiscal_intent_external_id_check CHECK ((external_id ~ '^fext:[a-f0-9]{48}$'::text)),
    CONSTRAINT billium_fiscal_intent_id_check CHECK ((id ~ '^fis_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_fiscal_intent_lookup_attempts_check CHECK (((lookup_attempts >= 0) AND (lookup_attempts <= 6))),
    CONSTRAINT billium_fiscal_intent_state_check CHECK ((state = ANY (ARRAY['prepared'::text, 'submitted'::text, 'unknown'::text, 'registered'::text, 'rejected_terminal'::text])))
);

ALTER TABLE ONLY billing_public.billium_fiscal_intent FORCE ROW LEVEL SECURITY;


--
-- Name: billium_fiscal_policy; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_fiscal_policy (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    execution_profile text NOT NULL,
    operation_kind text NOT NULL,
    policy_version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_fiscal_policy_execution_profile_check CHECK ((execution_profile = ANY (ARRAY['standalone-billium'::text, 'remote-billium'::text, 'embedded-commerz'::text]))),
    CONSTRAINT billium_fiscal_policy_id_check CHECK ((id ~ '^fpl_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_fiscal_policy_operation_kind_check CHECK ((operation_kind = ANY (ARRAY['charge'::text, 'capture'::text, 'refund'::text, 'correction'::text]))),
    CONSTRAINT billium_fiscal_policy_policy_version_check CHECK (((policy_version >= 1) AND (policy_version <= '4294967295'::bigint)))
);

ALTER TABLE ONLY billing_public.billium_fiscal_policy FORCE ROW LEVEL SECURITY;


--
-- Name: billium_fiscal_projection; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_fiscal_projection (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    namespace text NOT NULL COLLATE pg_catalog."C",
    attempt_ref text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    status text DEFAULT 'registered'::text NOT NULL,
    CONSTRAINT billium_fiscal_projection_id_check CHECK ((id ~ '^fpr_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_fiscal_projection_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'unknown'::text, 'registered'::text, 'rejected_terminal'::text])))
);

ALTER TABLE ONLY billing_public.billium_fiscal_projection FORCE ROW LEVEL SECURITY;


--
-- Name: billium_history_archive; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_history_archive (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    archive_digest text NOT NULL,
    archive_jcs text NOT NULL,
    signature text NOT NULL,
    CONSTRAINT billium_history_archive_archive_digest_check CHECK ((archive_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_history_archive FORCE ROW LEVEL SECURITY;


--
-- Name: billium_history_row; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_history_row (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    source_installation text NOT NULL,
    source_book text NOT NULL,
    source_table text NOT NULL,
    source_id text NOT NULL,
    revision bigint NOT NULL,
    alias text NOT NULL COLLATE pg_catalog."C",
    source_columns text NOT NULL,
    quarantine_reason text,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    CONSTRAINT billium_history_row_alias_check CHECK ((alias ~ '^[a-z]{3}_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_history_row_revision_check CHECK ((revision >= 0))
);

ALTER TABLE ONLY billing_public.billium_history_row FORCE ROW LEVEL SECURITY;


--
-- Name: billium_http_nonce; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_http_nonce (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    nonce text NOT NULL COLLATE pg_catalog."C",
    expires_at timestamp with time zone NOT NULL,
    CONSTRAINT billium_http_nonce_nonce_check CHECK ((nonce ~ '^[0-9a-f]{32}$'::text))
);

ALTER TABLE ONLY billing_public.billium_http_nonce FORCE ROW LEVEL SECURITY;


--
-- Name: billium_idempotency_receipt; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_idempotency_receipt (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    command_kind text NOT NULL,
    command_key text NOT NULL,
    digest text NOT NULL,
    outcome text DEFAULT 'in_progress'::text NOT NULL,
    result text,
    created_at timestamp with time zone DEFAULT transaction_timestamp() NOT NULL,
    completed_at timestamp with time zone,
    session_epoch bigint,
    CONSTRAINT billium_idempotency_receipt_check CHECK ((((outcome = 'in_progress'::text) = (result IS NULL)) AND ((outcome = 'in_progress'::text) = (completed_at IS NULL)))),
    CONSTRAINT billium_idempotency_receipt_command_key_check CHECK (((octet_length(command_key) >= 1) AND (octet_length(command_key) <= 200))),
    CONSTRAINT billium_idempotency_receipt_command_kind_check CHECK ((command_kind ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$'::text)),
    CONSTRAINT billium_idempotency_receipt_digest_check CHECK ((digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_idempotency_receipt_environment_check CHECK ((environment = ANY (ARRAY['live'::text, 'test'::text]))),
    CONSTRAINT billium_idempotency_receipt_id_check CHECK ((id ~ '^cmd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_idempotency_receipt_outcome_check CHECK ((outcome = ANY (ARRAY['in_progress'::text, 'accepted'::text, 'refused'::text]))),
    CONSTRAINT billium_idempotency_receipt_result_check CHECK (((octet_length(result) <= 65536) AND (jsonb_typeof((result)::jsonb) = 'object'::text))),
    CONSTRAINT billium_receipt_session_kind CHECK (((session_epoch IS NOT NULL) = ((outcome = 'accepted'::text) AND (command_kind <> ALL (ARRAY['platform.module.transition'::text, 'platform.authority.route'::text, 'usage.fact_submit'::text, 'usage.completeness.record.v1'::text, 'usage.finality.register'::text, 'usage.aggregate.freeze.v1'::text, 'rating.price_version.publish.v1'::text, 'rating.book.v1'::text, 'execution.callback_custody'::text, 'platform.history.apply'::text, 'platform.history.resume'::text, 'rating.tax_policy.publish.v1'::text, 'rating.quote.draft.v1'::text, 'rating.quote.accept.v1'::text, 'rating.quote.book.v1'::text])))))
);

ALTER TABLE ONLY billing_public.billium_idempotency_receipt FORCE ROW LEVEL SECURITY;


--
-- Name: billium_inbox_conflict; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_inbox_conflict (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    observation_scope text DEFAULT current_setting('billium.observation_scope'::text) NOT NULL,
    inbox_id text NOT NULL COLLATE pg_catalog."C",
    conflicting_digest text NOT NULL,
    payload text NOT NULL,
    CONSTRAINT billium_inbox_conflict_conflicting_digest_check CHECK ((conflicting_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_inbox_conflict_payload_check CHECK ((octet_length(payload) <= 65536))
);

ALTER TABLE ONLY billing_public.billium_inbox_conflict FORCE ROW LEVEL SECURITY;


--
-- Name: billium_inbox_message; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_inbox_message (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    observation_scope text DEFAULT current_setting('billium.observation_scope'::text) NOT NULL,
    partition_id text NOT NULL COLLATE pg_catalog."C",
    channel text NOT NULL,
    source_authority text NOT NULL,
    source_lineage text NOT NULL,
    external_event_id text NOT NULL COLLATE pg_catalog."C",
    source_sequence bigint NOT NULL,
    operation_ref text NOT NULL,
    operation_revision bigint NOT NULL,
    content_digest text NOT NULL,
    payload text NOT NULL,
    status text DEFAULT 'parked_gap'::text NOT NULL,
    result_ref text,
    attempts integer DEFAULT 0 NOT NULL,
    retry_at timestamp with time zone,
    proof_digest text,
    CONSTRAINT billium_inbox_message_attempts_check CHECK ((attempts >= 0)),
    CONSTRAINT billium_inbox_message_content_digest_check CHECK ((content_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_inbox_message_id_check CHECK ((id ~ '^ibx_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_inbox_message_operation_revision_check CHECK ((operation_revision >= 0)),
    CONSTRAINT billium_inbox_message_payload_check CHECK ((octet_length(payload) <= 65536)),
    CONSTRAINT billium_inbox_message_proof_digest_check CHECK ((proof_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_inbox_message_source_sequence_check CHECK ((source_sequence > 0)),
    CONSTRAINT billium_inbox_message_status_check CHECK ((status = ANY (ARRAY['parked_gap'::text, 'applied'::text, 'parked_dependency'::text, 'quarantined'::text])))
);

ALTER TABLE ONLY billing_public.billium_inbox_message FORCE ROW LEVEL SECURITY;


--
-- Name: billium_installation_state; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_installation_state (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    installation_ref text NOT NULL,
    incarnation bigint DEFAULT 1 NOT NULL,
    routing_epoch bigint DEFAULT 0 NOT NULL,
    dispatch_enabled boolean DEFAULT false NOT NULL,
    writer_checkpoint text,
    lease_epoch bigint DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT billium_installation_state_id_check CHECK ((id ~ '^ins_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_installation_state_incarnation_check CHECK ((incarnation >= 1)),
    CONSTRAINT billium_installation_state_installation_ref_check CHECK (((installation_ref <> ''::text) AND (length(installation_ref) <= 200))),
    CONSTRAINT billium_installation_state_lease_epoch_check CHECK ((lease_epoch >= 0)),
    CONSTRAINT billium_installation_state_routing_epoch_check CHECK ((routing_epoch >= 0)),
    CONSTRAINT billium_installation_state_writer_checkpoint_check CHECK (((writer_checkpoint IS NULL) OR (length(writer_checkpoint) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_installation_state FORCE ROW LEVEL SECURITY;


--
-- Name: billium_intent_binding; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_intent_binding (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    route_id text NOT NULL COLLATE pg_catalog."C",
    document text NOT NULL,
    source_context text GENERATED ALWAYS AS (((document)::jsonb ->> 'sourceContext'::text)) STORED NOT NULL,
    business_intent_ref text GENERATED ALWAYS AS (((document)::jsonb ->> 'businessIntentRef'::text)) STORED NOT NULL,
    operation_ref text GENERATED ALWAYS AS (((document)::jsonb ->> 'operationRef'::text)) STORED NOT NULL,
    command_key text GENERATED ALWAYS AS (((document)::jsonb ->> 'commandKey'::text)) STORED NOT NULL,
    is_refund boolean GENERATED ALWAYS AS ((((document)::jsonb ->> 'originalChargeRef'::text) IS NOT NULL)) STORED NOT NULL,
    CONSTRAINT billium_intent_binding_document_check CHECK ((jsonb_typeof((document)::jsonb) = 'object'::text)),
    CONSTRAINT billium_intent_binding_id_check CHECK ((id ~ '^bnd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_intent_binding FORCE ROW LEVEL SECURITY;


--
-- Name: billium_invoice; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_invoice (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    invoice_ref text NOT NULL,
    customer_ref text NOT NULL,
    currency text NOT NULL,
    total_minor bigint NOT NULL,
    tax_minor bigint NOT NULL,
    subtotal_minor bigint GENERATED ALWAYS AS ((total_minor - tax_minor)) STORED,
    snapshot billing_public.billium_ledger_snapshot NOT NULL,
    status text DEFAULT 'draft'::text NOT NULL,
    revision integer DEFAULT 1 NOT NULL,
    issued_at timestamp with time zone,
    credited_minor bigint DEFAULT 0 NOT NULL,
    allocated_minor bigint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_invoice_billing_account_ref_check CHECK (((octet_length(billing_account_ref) >= 1) AND (octet_length(billing_account_ref) <= 200))),
    CONSTRAINT billium_invoice_check CHECK (((tax_minor >= 0) AND (tax_minor <= total_minor))),
    CONSTRAINT billium_invoice_check1 CHECK (((credited_minor >= 0) AND (credited_minor <= total_minor))),
    CONSTRAINT billium_invoice_check2 CHECK (((status = 'draft'::text) = (issued_at IS NULL))),
    CONSTRAINT billium_invoice_check3 CHECK (((allocated_minor >= 0) AND (allocated_minor <= (total_minor - credited_minor)))),
    CONSTRAINT billium_invoice_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_invoice_id_check CHECK ((id ~ '^inv_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_invoice_invoice_ref_check CHECK (((octet_length(invoice_ref) >= 1) AND (octet_length(invoice_ref) <= 200))),
    CONSTRAINT billium_invoice_revision_check CHECK ((revision >= 1)),
    CONSTRAINT billium_invoice_status_check CHECK ((status = ANY (ARRAY['draft'::text, 'issued'::text, 'partially_paid'::text, 'paid'::text, 'uncollectible'::text]))),
    CONSTRAINT billium_invoice_total_minor_check CHECK ((total_minor >= 0))
);

ALTER TABLE ONLY billing_public.billium_invoice FORCE ROW LEVEL SECURITY;


--
-- Name: billium_invoice_issue_source; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_invoice_issue_source (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    occurred_at timestamp with time zone NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_invoice_issue_source_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_invoice_issue_source_id_check CHECK ((id ~ '^fct_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_invoice_issue_source FORCE ROW LEVEL SECURITY;


--
-- Name: billium_invoice_line; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_invoice_line (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    invoice_id text NOT NULL COLLATE pg_catalog."C",
    obligation_id text NOT NULL COLLATE pg_catalog."C",
    "position" integer NOT NULL,
    amount_minor bigint NOT NULL,
    tax_minor bigint NOT NULL,
    snapshot billing_public.billium_ledger_snapshot NOT NULL,
    CONSTRAINT billium_invoice_line_amount_minor_check CHECK ((amount_minor >= 0)),
    CONSTRAINT billium_invoice_line_check CHECK (((tax_minor >= 0) AND (tax_minor <= amount_minor))),
    CONSTRAINT billium_invoice_line_position_check CHECK ((("position" >= 0) AND ("position" <= 499)))
);

ALTER TABLE ONLY billing_public.billium_invoice_line FORCE ROW LEVEL SECURITY;


--
-- Name: billium_ledger_origin; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_ledger_origin (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_ref text NOT NULL
);

ALTER TABLE ONLY billing_public.billium_ledger_origin FORCE ROW LEVEL SECURITY;


--
-- Name: billium_legal_doc_id; Type: SEQUENCE; Schema: billing_public; Owner: -
--

CREATE SEQUENCE billing_public.billium_legal_doc_id
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;


--
-- Name: billium_module_state; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_module_state (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    installation_ref text NOT NULL,
    module_id text NOT NULL,
    state text NOT NULL,
    config_revision bigint NOT NULL,
    schema_version integer NOT NULL,
    generation bigint NOT NULL,
    last_transition_ref text,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT billium_module_state_config_revision_check CHECK ((config_revision >= 1)),
    CONSTRAINT billium_module_state_generation_check CHECK ((generation >= 1)),
    CONSTRAINT billium_module_state_id_check CHECK ((id ~ '^mod_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_module_state_installation_ref_check CHECK (((installation_ref <> ''::text) AND (length(installation_ref) <= 200))),
    CONSTRAINT billium_module_state_last_transition_ref_check CHECK (((last_transition_ref IS NULL) OR ((last_transition_ref <> ''::text) AND (length(last_transition_ref) <= 200)))),
    CONSTRAINT billium_module_state_module_id_check CHECK (((module_id ~ '^[a-z][a-z0-9_]*$'::text) AND (length(module_id) <= 64))),
    CONSTRAINT billium_module_state_schema_version_check CHECK ((schema_version >= 0)),
    CONSTRAINT billium_module_state_state_check CHECK ((state = ANY (ARRAY['accepting'::text, 'draining'::text, 'recovery_only'::text, 'retired'::text])))
);

ALTER TABLE ONLY billing_public.billium_module_state FORCE ROW LEVEL SECURITY;


--
-- Name: billium_module_transitions; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_module_transitions (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    transition_ref text NOT NULL,
    installation_ref text NOT NULL,
    module_id text NOT NULL,
    from_state text,
    to_state text NOT NULL,
    from_generation bigint,
    to_generation bigint NOT NULL,
    actor_ref text NOT NULL,
    evidence_ref text,
    reason text NOT NULL,
    occurred_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT billium_module_transitions_actor_ref_check CHECK (((actor_ref <> ''::text) AND (length(actor_ref) <= 200))),
    CONSTRAINT billium_module_transitions_evidence_ref_check CHECK (((evidence_ref IS NULL) OR ((evidence_ref <> ''::text) AND (length(evidence_ref) <= 200)))),
    CONSTRAINT billium_module_transitions_from_generation_check CHECK ((from_generation >= 1)),
    CONSTRAINT billium_module_transitions_from_state_check CHECK ((from_state = ANY (ARRAY['accepting'::text, 'draining'::text, 'recovery_only'::text, 'retired'::text]))),
    CONSTRAINT billium_module_transitions_generation CHECK ((((from_generation IS NULL) AND (from_state IS NULL) AND (to_generation = 1)) OR ((from_generation IS NOT NULL) AND (from_state IS NOT NULL) AND (to_generation = (from_generation + 1))))),
    CONSTRAINT billium_module_transitions_id_check CHECK ((id ~ '^mtr_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_module_transitions_installation_ref_check CHECK (((installation_ref <> ''::text) AND (length(installation_ref) <= 200))),
    CONSTRAINT billium_module_transitions_module_id_check CHECK ((module_id ~ '^[a-z][a-z0-9_]*$'::text)),
    CONSTRAINT billium_module_transitions_reason_check CHECK (((reason <> ''::text) AND (length(reason) <= 1000))),
    CONSTRAINT billium_module_transitions_to_generation_check CHECK ((to_generation >= 1)),
    CONSTRAINT billium_module_transitions_to_state_check CHECK ((to_state = ANY (ARRAY['accepting'::text, 'draining'::text, 'recovery_only'::text, 'retired'::text]))),
    CONSTRAINT billium_module_transitions_transition_ref_check CHECK (((transition_ref <> ''::text) AND (length(transition_ref) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_module_transitions FORCE ROW LEVEL SECURITY;


--
-- Name: billium_money_commit_log; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_money_commit_log (
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    commit_no bigint NOT NULL,
    tenant_id billing_public.billium_tenant_id NOT NULL,
    installation_ref text NOT NULL,
    seller_ref text NOT NULL,
    environment text NOT NULL,
    kind text NOT NULL,
    session_epoch bigint NOT NULL
);

ALTER TABLE ONLY billing_public.billium_money_commit_log FORCE ROW LEVEL SECURITY;


--
-- Name: billium_money_commit_log_commit_no_seq; Type: SEQUENCE; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_money_commit_log ALTER COLUMN commit_no ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME billing_public.billium_money_commit_log_commit_no_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);


--
-- Name: billium_obligation; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_obligation (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    obligation_ref text NOT NULL,
    basis_ref text NOT NULL,
    customer_ref text NOT NULL,
    component_ref text NOT NULL,
    terms_digest text NOT NULL,
    price_version_ref text,
    tax_snapshot_ref text,
    currency text NOT NULL,
    amount_due_minor bigint NOT NULL,
    due_at timestamp with time zone,
    collection_eligible_at timestamp with time zone,
    due_policy text,
    revision integer DEFAULT 1 NOT NULL,
    adjusted_minor bigint DEFAULT 0 NOT NULL,
    credited_minor bigint DEFAULT 0 NOT NULL,
    open_minor bigint GENERATED ALWAYS AS ((((((amount_due_minor)::numeric + (adjusted_minor)::numeric) - (credited_minor)::numeric) - (allocated_minor)::numeric))::bigint) STORED,
    allocated_minor bigint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_obligation_allocated_minor_check CHECK ((allocated_minor >= 0)),
    CONSTRAINT billium_obligation_amount_due_minor_check CHECK ((amount_due_minor >= 0)),
    CONSTRAINT billium_obligation_billing_account_ref_check CHECK (((octet_length(billing_account_ref) >= 1) AND (octet_length(billing_account_ref) <= 200))),
    CONSTRAINT billium_obligation_check CHECK (((((amount_due_minor)::numeric + (adjusted_minor)::numeric) >= (credited_minor)::numeric) AND (((amount_due_minor)::numeric + (adjusted_minor)::numeric) <= ('9223372036854775807'::bigint)::numeric))),
    CONSTRAINT billium_obligation_credited_minor_check CHECK ((credited_minor >= 0)),
    CONSTRAINT billium_obligation_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_obligation_due_policy_check CHECK ((jsonb_typeof((due_policy)::jsonb) = 'object'::text)),
    CONSTRAINT billium_obligation_id_check CHECK ((id ~ '^obl_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_obligation_obligation_ref_check CHECK (((octet_length(obligation_ref) >= 1) AND (octet_length(obligation_ref) <= 200))),
    CONSTRAINT billium_obligation_open_minor_check CHECK ((open_minor >= 0)),
    CONSTRAINT billium_obligation_revision_check CHECK ((revision >= 1)),
    CONSTRAINT billium_obligation_terms_digest_check CHECK ((terms_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_obligation FORCE ROW LEVEL SECURITY;


--
-- Name: billium_obligation_view; Type: VIEW; Schema: billing_public; Owner: -
--

CREATE VIEW billing_public.billium_obligation_view WITH (security_invoker='true') AS
 SELECT o.id,
    o.tenant_id,
    o.installation_ref,
    o.seller_ref,
    o.environment,
    o.billing_account_ref,
    o.obligation_ref,
    o.basis_ref,
    o.customer_ref,
    o.component_ref,
    o.terms_digest,
    o.price_version_ref,
    o.tax_snapshot_ref,
    o.currency,
    o.amount_due_minor,
    o.due_at,
    o.collection_eligible_at,
    o.due_policy,
    o.revision,
    i.invoice_ref,
        CASE
            WHEN (o.open_minor = 0) THEN 'settled'::text
            ELSE 'open'::text
        END AS status,
    o.open_minor
   FROM ((billing_public.billium_obligation o
     LEFT JOIN billing_public.billium_invoice_line l ON ((l.obligation_id = o.id)))
     LEFT JOIN billing_public.billium_invoice i ON ((i.id = l.invoice_id)));


--
-- Name: billium_observed_payment; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_observed_payment (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    source_authority text NOT NULL,
    operation_ref text NOT NULL,
    parent_id text COLLATE pg_catalog."C",
    owner_namespace text,
    provider_account_ref text NOT NULL,
    business_intent_ref text NOT NULL,
    currency text NOT NULL,
    applied_revision bigint,
    held boolean DEFAULT false NOT NULL,
    allocated_minor bigint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_observed_payment_allocated_minor_check CHECK ((allocated_minor >= 0)),
    CONSTRAINT billium_observed_payment_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_observed_payment_id_check CHECK ((id ~ '^pay_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_observed_payment FORCE ROW LEVEL SECURITY;


--
-- Name: billium_opaque_receipt_lookup; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_opaque_receipt_lookup (
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    installation_ref text NOT NULL,
    seller_ref text NOT NULL,
    environment text NOT NULL,
    receipt_class text NOT NULL,
    receipt_ref text NOT NULL,
    CONSTRAINT billium_opaque_receipt_lookup_receipt_class_check CHECK (((octet_length(receipt_class) >= 1) AND (octet_length(receipt_class) <= 200))),
    CONSTRAINT billium_opaque_receipt_lookup_receipt_ref_check CHECK (((octet_length(receipt_ref) >= 1) AND (octet_length(receipt_ref) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_opaque_receipt_lookup FORCE ROW LEVEL SECURITY;


--
-- Name: billium_opaque_receipt_source; Type: VIEW; Schema: billing_public; Owner: -
--

CREATE VIEW billing_public.billium_opaque_receipt_source WITH (security_invoker='true') AS
 SELECT id AS receipt_id,
    tenant_id,
    installation_ref,
    seller_ref,
    environment,
    ((result)::jsonb ->> 'class'::text) AS receipt_class,
    ((result)::jsonb #>> '{body,receiptRef}'::text[]) AS receipt_ref
   FROM billing_public.billium_idempotency_receipt
  WHERE ((outcome = 'accepted'::text) AND (jsonb_typeof(((result)::jsonb #> '{body,receiptRef}'::text[])) = 'string'::text) AND ((octet_length(((result)::jsonb ->> 'class'::text)) >= 1) AND (octet_length(((result)::jsonb ->> 'class'::text)) <= 200)) AND ((octet_length(((result)::jsonb #>> '{body,receiptRef}'::text[])) >= 1) AND (octet_length(((result)::jsonb #>> '{body,receiptRef}'::text[])) <= 200)));


--
-- Name: billium_outbox_command; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_outbox_command (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    command_ref text NOT NULL COLLATE pg_catalog."C",
    owner_module_id text NOT NULL,
    envelope text NOT NULL,
    CONSTRAINT billium_outbox_command_envelope_check CHECK ((octet_length(envelope) <= 65536)),
    CONSTRAINT billium_outbox_command_id_check CHECK ((id ~ '^cmd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_outbox_command FORCE ROW LEVEL SECURITY;


--
-- Name: billium_outbox_delivery; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_outbox_delivery (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    message_id text NOT NULL COLLATE pg_catalog."C",
    destination_ref text NOT NULL COLLATE pg_catalog."C",
    lane text GENERATED ALWAYS AS ("left"(message_id, 3)) STORED,
    event_id text GENERATED ALWAYS AS (
CASE
    WHEN ("left"(message_id, 3) = 'evt'::text) THEN message_id
    ELSE NULL::text
END) STORED COLLATE pg_catalog."C",
    command_id text GENERATED ALWAYS AS (
CASE
    WHEN ("left"(message_id, 3) = 'cmd'::text) THEN message_id
    ELSE NULL::text
END) STORED COLLATE pg_catalog."C",
    status text DEFAULT 'pending'::text NOT NULL,
    available_at timestamp with time zone DEFAULT transaction_timestamp() NOT NULL,
    claim_token text COLLATE pg_catalog."C",
    claim_until timestamp with time zone,
    attempts bigint DEFAULT 0 NOT NULL,
    consecutive_failures integer DEFAULT 0 NOT NULL,
    last_error_class text,
    delivered_at timestamp with time zone,
    CONSTRAINT billium_outbox_delivery_attempts_check CHECK ((attempts >= 0)),
    CONSTRAINT billium_outbox_delivery_check CHECK (((status = 'in_flight'::text) = ((claim_token IS NOT NULL) AND (claim_until IS NOT NULL)))),
    CONSTRAINT billium_outbox_delivery_check1 CHECK (((status = 'delivered'::text) = (delivered_at IS NOT NULL))),
    CONSTRAINT billium_outbox_delivery_consecutive_failures_check CHECK ((consecutive_failures >= 0)),
    CONSTRAINT billium_outbox_delivery_destination_ref_check CHECK (((octet_length(destination_ref) >= 1) AND (octet_length(destination_ref) <= 200))),
    CONSTRAINT billium_outbox_delivery_lane_check CHECK ((lane = ANY (ARRAY['evt'::text, 'cmd'::text]))),
    CONSTRAINT billium_outbox_delivery_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'in_flight'::text, 'delivered'::text, 'parked'::text])))
);

ALTER TABLE ONLY billing_public.billium_outbox_delivery FORCE ROW LEVEL SECURITY;


--
-- Name: billium_outbox_event; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_outbox_event (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    type text NOT NULL,
    occurred_at timestamp with time zone NOT NULL,
    payload text NOT NULL,
    tx_id xid8 DEFAULT pg_current_xact_id() NOT NULL,
    ordinal bigint NOT NULL,
    CONSTRAINT billium_outbox_event_id_check CHECK ((id ~ '^evt_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_outbox_event_payload_check CHECK ((jsonb_typeof((payload)::jsonb) = 'object'::text)),
    CONSTRAINT billium_outbox_event_type_check CHECK (((octet_length(type) >= 1) AND (octet_length(type) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_outbox_event FORCE ROW LEVEL SECURITY;


--
-- Name: billium_outbox_event_ordinal_seq; Type: SEQUENCE; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_outbox_event ALTER COLUMN ordinal ADD GENERATED ALWAYS AS IDENTITY (
    SEQUENCE NAME billing_public.billium_outbox_event_ordinal_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);


--
-- Name: billium_outbox_watermark; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_outbox_watermark (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    pruned_tx_id xid8 DEFAULT '0'::xid8 NOT NULL,
    pruned_ordinal bigint DEFAULT 0 NOT NULL
);

ALTER TABLE ONLY billing_public.billium_outbox_watermark FORCE ROW LEVEL SECURITY;


--
-- Name: billium_payment_revision; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_payment_revision (
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    payment_id text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    received_at timestamp with time zone DEFAULT transaction_timestamp() NOT NULL,
    material_digest text NOT NULL,
    proof_digest text,
    receipt_ref text NOT NULL,
    state text NOT NULL,
    requested_minor bigint NOT NULL,
    authorized_minor bigint NOT NULL,
    captured_minor bigint NOT NULL,
    refunded_minor bigint NOT NULL,
    mode text NOT NULL,
    hold_reason text,
    CONSTRAINT billium_payment_revision_authorized_minor_check CHECK ((authorized_minor >= 0)),
    CONSTRAINT billium_payment_revision_captured_minor_check CHECK ((captured_minor >= 0)),
    CONSTRAINT billium_payment_revision_material_digest_check CHECK ((material_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_payment_revision_mode_check CHECK ((mode = ANY (ARRAY['assign'::text, 'refund_detail'::text, 'hold'::text, 'stale'::text]))),
    CONSTRAINT billium_payment_revision_proof_digest_check CHECK ((proof_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_payment_revision_refunded_minor_check CHECK ((refunded_minor >= 0)),
    CONSTRAINT billium_payment_revision_requested_minor_check CHECK ((requested_minor > 0)),
    CONSTRAINT billium_payment_revision_revision_check CHECK ((revision >= 0))
);

ALTER TABLE ONLY billing_public.billium_payment_revision FORCE ROW LEVEL SECURITY;


--
-- Name: billium_pending_payment_observation; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_pending_payment_observation (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id NOT NULL,
    installation_ref text NOT NULL,
    seller_ref text NOT NULL,
    environment text NOT NULL,
    source_authority text NOT NULL,
    operation_ref text NOT NULL
);

ALTER TABLE ONLY billing_public.billium_pending_payment_observation FORCE ROW LEVEL SECURITY;


--
-- Name: billium_rating_booked_charge; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_rating_booked_charge (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    quote_id text NOT NULL COLLATE pg_catalog."C",
    revision_digest text NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    total_minor bigint NOT NULL,
    currency text NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_rating_booked_charge_check CHECK ((((jsonb_typeof((body)::jsonb) = 'object'::text) AND (((body)::jsonb ->> 'charge_id'::text) = id) AND (((body)::jsonb ->> 'quote_id'::text) = quote_id) AND (((body)::jsonb ->> 'revision_digest'::text) = revision_digest)) IS TRUE)),
    CONSTRAINT billium_rating_booked_charge_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_rating_booked_charge_id_check CHECK ((id ~ '^chg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_rating_booked_charge_revision_digest_check CHECK ((revision_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_rating_booked_charge FORCE ROW LEVEL SECURITY;


--
-- Name: billium_rating_price_version; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_rating_price_version (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    price_ref text NOT NULL COLLATE pg_catalog."C",
    version bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_rating_price_version_check CHECK ((((jsonb_typeof((body)::jsonb) = 'object'::text) AND (((body)::jsonb ->> 'sellerRef'::text) = seller_ref) AND (((body)::jsonb #>> '{key,priceRef}'::text[]) = price_ref) AND (((body)::jsonb #>> '{key,version}'::text[]) = (version)::text)) IS TRUE)),
    CONSTRAINT billium_rating_price_version_id_check CHECK ((id ~ '^rat_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_rating_price_version_price_ref_check CHECK (((octet_length(price_ref) >= 1) AND (octet_length(price_ref) <= 200))),
    CONSTRAINT billium_rating_price_version_version_check CHECK ((version > 0))
);

ALTER TABLE ONLY billing_public.billium_rating_price_version FORCE ROW LEVEL SECURITY;


--
-- Name: billium_rating_quote; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_rating_quote (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL COLLATE pg_catalog."C",
    source_revision text NOT NULL COLLATE pg_catalog."C",
    currency text NOT NULL,
    revision_digest text NOT NULL,
    state text NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    accepted_at timestamp with time zone,
    booked_at timestamp with time zone,
    charge_id text COLLATE pg_catalog."C",
    snapshot_body text NOT NULL,
    CONSTRAINT billium_rating_quote_billing_account_ref_check CHECK (((octet_length(billing_account_ref) >= 1) AND (octet_length(billing_account_ref) <= 200))),
    CONSTRAINT billium_rating_quote_charge_id_check CHECK (((charge_id IS NULL) OR (charge_id ~ '^chg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))),
    CONSTRAINT billium_rating_quote_check CHECK ((((jsonb_typeof((snapshot_body)::jsonb) = 'object'::text) AND (((snapshot_body)::jsonb ->> 'quote_id'::text) = id) AND (((snapshot_body)::jsonb ->> 'revision_digest'::text) = revision_digest)) IS TRUE)),
    CONSTRAINT billium_rating_quote_check1 CHECK ((((state = 'DRAFT'::text) AND (accepted_at IS NULL) AND (booked_at IS NULL) AND (charge_id IS NULL)) OR ((state = 'ACCEPTED'::text) AND (accepted_at IS NOT NULL) AND (booked_at IS NULL) AND (charge_id IS NULL)) OR ((state = 'BOOKED'::text) AND (accepted_at IS NOT NULL) AND (booked_at IS NOT NULL) AND (charge_id IS NOT NULL)))),
    CONSTRAINT billium_rating_quote_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_rating_quote_id_check CHECK ((id ~ '^qte_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_rating_quote_revision_digest_check CHECK ((revision_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_rating_quote_source_revision_check CHECK (((octet_length(source_revision) >= 1) AND (octet_length(source_revision) <= 200))),
    CONSTRAINT billium_rating_quote_state_check CHECK ((state = ANY (ARRAY['DRAFT'::text, 'ACCEPTED'::text, 'BOOKED'::text])))
);

ALTER TABLE ONLY billing_public.billium_rating_quote FORCE ROW LEVEL SECURITY;


--
-- Name: billium_rating_run; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_rating_run (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    occurrence_ref text NOT NULL COLLATE pg_catalog."C",
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    input_digest text NOT NULL,
    body text NOT NULL,
    booking_part smallint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_rating_run_booking_part_check CHECK ((booking_part = ANY (ARRAY[0, 1]))),
    CONSTRAINT billium_rating_run_check CHECK ((((((body)::jsonb ->> 'runRef'::text) = id) AND (((body)::jsonb #>> '{basis,sellerRef}'::text[]) = seller_ref) AND (((body)::jsonb #>> '{basis,environment}'::text[]) = environment) AND (((body)::jsonb #>> '{basis,occurrence,occurrenceRef}'::text[]) = occurrence_ref)) IS TRUE)),
    CONSTRAINT billium_rating_run_id_check CHECK ((id ~ '^rat_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_rating_run_input_digest_check CHECK ((input_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_rating_run_occurrence_ref_check CHECK (((octet_length(occurrence_ref) >= 1) AND (octet_length(occurrence_ref) <= 200)))
);

ALTER TABLE ONLY billing_public.billium_rating_run FORCE ROW LEVEL SECURITY;


--
-- Name: billium_rating_tax_policy; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_rating_tax_policy (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    policy_ref text NOT NULL COLLATE pg_catalog."C",
    policy_version text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_rating_tax_policy_check CHECK ((((jsonb_typeof((body)::jsonb) = 'object'::text) AND (((body)::jsonb #>> '{pin,policyRef}'::text[]) = policy_ref) AND (((body)::jsonb #>> '{pin,revision}'::text[]) = (revision)::text) AND (((body)::jsonb #>> '{policy,policyRef}'::text[]) = policy_ref) AND (((body)::jsonb #>> '{policy,policyVersion}'::text[]) = policy_version)) IS TRUE)),
    CONSTRAINT billium_rating_tax_policy_id_check CHECK ((id ~ '^txp_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_rating_tax_policy_revision_check CHECK ((revision > 0))
);

ALTER TABLE ONLY billing_public.billium_rating_tax_policy FORCE ROW LEVEL SECURITY;


--
-- Name: billium_receivable_correction; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_receivable_correction (
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    invoice_id text COLLATE pg_catalog."C",
    obligation_id text COLLATE pg_catalog."C",
    issue_receipt_id text COLLATE pg_catalog."C",
    kind text NOT NULL,
    occurred_at timestamp with time zone NOT NULL,
    evidence text NOT NULL,
    part integer DEFAULT 0 NOT NULL,
    CONSTRAINT billium_receivable_correction_check CHECK (
CASE
    WHEN (kind = 'obligation.adjusted.v1'::text) THEN ((obligation_id IS NOT NULL) AND (issue_receipt_id IS NULL))
    ELSE ((kind = ANY (ARRAY['credit_note.issued.v1'::text, 'write_off.recorded.v1'::text, 'write_off.reversed.v1'::text])) AND (invoice_id IS NOT NULL) AND (issue_receipt_id IS NOT NULL))
END),
    CONSTRAINT billium_receivable_correction_evidence_check CHECK ((jsonb_typeof((evidence)::jsonb) = 'object'::text)),
    CONSTRAINT billium_receivable_correction_part_check CHECK ((part >= 0))
);

ALTER TABLE ONLY billing_public.billium_receivable_correction FORCE ROW LEVEL SECURITY;


--
-- Name: billium_refund_comparison; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_refund_comparison (
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    payment_id text NOT NULL COLLATE pg_catalog."C",
    basis_digest text NOT NULL,
    mismatch boolean NOT NULL,
    resolved_by text COLLATE pg_catalog."C"
);

ALTER TABLE ONLY billing_public.billium_refund_comparison FORCE ROW LEVEL SECURITY;


--
-- Name: billium_refund_hold; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_refund_hold (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    payment_id text NOT NULL COLLATE pg_catalog."C",
    source_authority text NOT NULL,
    payment_ref text NOT NULL COLLATE pg_catalog."C",
    operation_ref text NOT NULL COLLATE pg_catalog."C",
    policy_version text NOT NULL,
    currency text NOT NULL,
    requested_minor bigint NOT NULL,
    target_json text NOT NULL,
    plan_json text NOT NULL,
    request_payload text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    evidence_ref text,
    created_at timestamp with time zone NOT NULL,
    settled_at timestamp with time zone,
    CONSTRAINT billium_refund_hold_check CHECK ((((state = 'pending'::text) AND (settled_at IS NULL)) OR ((state = ANY (ARRAY['confirmed'::text, 'declined'::text])) AND (settled_at IS NOT NULL)))),
    CONSTRAINT billium_refund_hold_currency_check CHECK ((currency ~ '^[A-Z]{3}$'::text)),
    CONSTRAINT billium_refund_hold_id_check CHECK ((id ~ '^rhd_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_refund_hold_plan_json_check CHECK ((jsonb_typeof((plan_json)::jsonb) = 'object'::text)),
    CONSTRAINT billium_refund_hold_request_payload_check CHECK ((jsonb_typeof((request_payload)::jsonb) = 'object'::text)),
    CONSTRAINT billium_refund_hold_requested_minor_check CHECK ((requested_minor > 0)),
    CONSTRAINT billium_refund_hold_state_check CHECK ((state = ANY (ARRAY['pending'::text, 'confirmed'::text, 'declined'::text]))),
    CONSTRAINT billium_refund_hold_target_json_check CHECK ((jsonb_typeof((target_json)::jsonb) = 'object'::text))
);

ALTER TABLE ONLY billing_public.billium_refund_hold FORCE ROW LEVEL SECURITY;


--
-- Name: billium_schedule_occurrence; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_schedule_occurrence (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    occurrence_ref text NOT NULL COLLATE pg_catalog."C",
    schedule_ref text NOT NULL COLLATE pg_catalog."C",
    revision_id text NOT NULL COLLATE pg_catalog."C",
    component_ref text NOT NULL COLLATE pg_catalog."C",
    purpose text NOT NULL,
    ordinal bigint NOT NULL,
    period_start timestamp with time zone NOT NULL,
    period_end timestamp with time zone NOT NULL,
    inputs_digest text NOT NULL,
    rated_basis_ref text NOT NULL COLLATE pg_catalog."C",
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    no_charge_receipt text,
    booking_part smallint DEFAULT 0 NOT NULL,
    CONSTRAINT billium_schedule_occurrence_booking_part_check CHECK ((booking_part = ANY (ARRAY[0, 1]))),
    CONSTRAINT billium_schedule_occurrence_check CHECK ((period_end > period_start)),
    CONSTRAINT billium_schedule_occurrence_check1 CHECK ((((((body)::jsonb ->> 'id'::text) = id) AND (((body)::jsonb ->> 'occurrenceRef'::text) = occurrence_ref) AND (((body)::jsonb ->> 'scheduleRef'::text) = schedule_ref) AND (((body)::jsonb ->> 'ratedBasisRef'::text) = rated_basis_ref) AND ((((body)::jsonb #>> '{period,servicePeriod,start}'::text[]))::timestamp with time zone = period_start) AND ((((body)::jsonb #>> '{period,servicePeriod,end}'::text[]))::timestamp with time zone = period_end)) IS TRUE)),
    CONSTRAINT billium_schedule_occurrence_check2 CHECK ((
CASE ((body)::jsonb #>> '{outcome,state}'::text[])
    WHEN 'obligated'::text THEN (no_charge_receipt IS NULL)
    WHEN 'no_charge'::text THEN ((((no_charge_receipt)::jsonb ->> 'schema'::text) = 'occurrence.no_charge.v1'::text) AND (((no_charge_receipt)::jsonb ->> 'digest'::text) = ((body)::jsonb #>> '{outcome,digest}'::text[])) AND (((no_charge_receipt)::jsonb ->> 'billingOccurrenceRef'::text) = occurrence_ref) AND (((no_charge_receipt)::jsonb ->> 'sellerRef'::text) = seller_ref))
    ELSE false
END IS TRUE)),
    CONSTRAINT billium_schedule_occurrence_component_ref_check CHECK (((octet_length(component_ref) >= 1) AND (octet_length(component_ref) <= 200))),
    CONSTRAINT billium_schedule_occurrence_id_check CHECK ((id ~ '^occ_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_schedule_occurrence_inputs_digest_check CHECK ((inputs_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_schedule_occurrence_occurrence_ref_check CHECK ((occurrence_ref ~ '^occ_[0-9a-f]{48}$'::text)),
    CONSTRAINT billium_schedule_occurrence_ordinal_check CHECK (((ordinal >= 0) AND (ordinal <= 100000))),
    CONSTRAINT billium_schedule_occurrence_purpose_check CHECK ((purpose = ANY (ARRAY['recurring_charge'::text, 'usage_settlement'::text])))
);

ALTER TABLE ONLY billing_public.billium_schedule_occurrence FORCE ROW LEVEL SECURITY;


--
-- Name: billium_schedule_occurrence_amendment; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_schedule_occurrence_amendment (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    occurrence_id text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_schedule_occurrence_amendment_check CHECK ((((((body)::jsonb ->> 'scheduleRevision'::text) = (revision)::text) AND (((body)::jsonb ->> 'kind'::text) = ANY (ARRAY['revision_confirmed'::text, 'amendment_required'::text]))) IS TRUE)),
    CONSTRAINT billium_schedule_occurrence_amendment_revision_check CHECK ((revision > 1))
);

ALTER TABLE ONLY billing_public.billium_schedule_occurrence_amendment FORCE ROW LEVEL SECURITY;


--
-- Name: billium_schedule_revision; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_schedule_revision (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    schedule_ref text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_schedule_revision_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_schedule_revision_id_check CHECK ((id ~ '^rev_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_schedule_revision_revision_check CHECK ((revision > 0)),
    CONSTRAINT billium_schedule_revision_schedule_ref_check CHECK ((schedule_ref ~ '^sch_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_schedule_revision FORCE ROW LEVEL SECURITY;


--
-- Name: billium_schedule_usage_correction; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_schedule_usage_correction (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    occurrence_id text NOT NULL COLLATE pg_catalog."C",
    occurrence_ref text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    snapshot_ref text NOT NULL COLLATE pg_catalog."C",
    input_digest text NOT NULL,
    body text NOT NULL,
    rated_body text NOT NULL,
    CONSTRAINT billium_schedule_usage_correction_check CHECK ((((((body)::jsonb ->> 'correctedBasisRef'::text) = id) AND (((body)::jsonb ->> 'occurrenceRef'::text) = occurrence_ref) AND (((body)::jsonb ->> 'correctionRevision'::text) = (revision)::text) AND (((body)::jsonb ->> 'correctionRef'::text) ~ '^corr_[0-9a-f]{48}$'::text) AND (((body)::jsonb ->> 'ratedDigest'::text) = ((rated_body)::jsonb ->> 'ratedDigest'::text)) AND (((body)::jsonb ->> 'sourceDigest'::text) = ((rated_body)::jsonb #>> '{basis,occurrence,sourceDigest}'::text[])) AND (((body)::jsonb -> 'servicePeriod'::text) = ((rated_body)::jsonb #> '{basis,occurrence,period}'::text[])) AND (((rated_body)::jsonb ->> 'runRef'::text) = id) AND (((rated_body)::jsonb #>> '{basis,sellerRef}'::text[]) = seller_ref) AND (((rated_body)::jsonb #>> '{basis,environment}'::text[]) = environment) AND (((rated_body)::jsonb #>> '{basis,occurrence,occurrenceRef}'::text[]) = occurrence_ref) AND (((rated_body)::jsonb #>> '{basis,components,0,usage,source,snapshotRef}'::text[]) = snapshot_ref)) IS TRUE)),
    CONSTRAINT billium_schedule_usage_correction_id_check CHECK ((id ~ '^rat_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_schedule_usage_correction_input_digest_check CHECK ((input_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_schedule_usage_correction_revision_check CHECK ((revision > 0))
);

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction FORCE ROW LEVEL SECURITY;


--
-- Name: billium_settlement_intent; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_settlement_intent (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    business_intent_ref text NOT NULL,
    status text DEFAULT 'open'::text NOT NULL,
    revision integer DEFAULT 1 NOT NULL,
    CONSTRAINT billium_settlement_intent_id_check CHECK ((id ~ '^sti_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_settlement_intent_revision_check CHECK ((revision > 0)),
    CONSTRAINT billium_settlement_intent_status_check CHECK ((status = ANY (ARRAY['open'::text, 'applied'::text, 'closed_no_effect'::text])))
);

ALTER TABLE ONLY billing_public.billium_settlement_intent FORCE ROW LEVEL SECURITY;


--
-- Name: billium_settlement_intent_closure; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_settlement_intent_closure (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    intent_id text NOT NULL COLLATE pg_catalog."C",
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    evidence text NOT NULL,
    CONSTRAINT billium_settlement_intent_closure_evidence_check CHECK ((jsonb_typeof((evidence)::jsonb) = 'object'::text))
);

ALTER TABLE ONLY billing_public.billium_settlement_intent_closure FORCE ROW LEVEL SECURITY;


--
-- Name: billium_settlement_target; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_settlement_target (
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    billing_account_ref text NOT NULL,
    currency text NOT NULL,
    intent_id text NOT NULL COLLATE pg_catalog."C",
    obligation_id text NOT NULL COLLATE pg_catalog."C",
    "position" integer NOT NULL,
    CONSTRAINT billium_settlement_target_position_check CHECK (("position" >= 0))
);

ALTER TABLE ONLY billing_public.billium_settlement_target FORCE ROW LEVEL SECURITY;


--
-- Name: billium_sponsored_slot; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_sponsored_slot (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    assignment_ref text NOT NULL COLLATE pg_catalog."C",
    period_start timestamp with time zone NOT NULL,
    base_occurrence_ref text NOT NULL COLLATE pg_catalog."C",
    overage_occurrence_ref text NOT NULL COLLATE pg_catalog."C",
    commercial_basis_ref text NOT NULL,
    normalization_ref text NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    input_digest text NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_sponsored_slot_assignment_ref_check CHECK (((octet_length(assignment_ref) >= 1) AND (octet_length(assignment_ref) <= 200))),
    CONSTRAINT billium_sponsored_slot_check CHECK ((((((body)::jsonb ->> 'id'::text) = id) AND (((body)::jsonb ->> 'assignmentRef'::text) = assignment_ref) AND (((body)::jsonb #>> '{base,occurrenceRef}'::text[]) = base_occurrence_ref) AND (((body)::jsonb #>> '{overage,occurrenceRef}'::text[]) = overage_occurrence_ref) AND (((body)::jsonb #> '{base,period,servicePeriod}'::text[]) = ((body)::jsonb #> '{overage,period,servicePeriod}'::text[])) AND ((((body)::jsonb #>> '{base,period,servicePeriod,start}'::text[]))::timestamp with time zone = period_start)) IS TRUE)),
    CONSTRAINT billium_sponsored_slot_check1 CHECK ((base_occurrence_ref <> overage_occurrence_ref)),
    CONSTRAINT billium_sponsored_slot_id_check CHECK ((id ~ '^slt_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_sponsored_slot_input_digest_check CHECK ((input_digest ~ '^sha256:[0-9a-f]{64}$'::text))
);

ALTER TABLE ONLY billing_public.billium_sponsored_slot FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_aggregate; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_aggregate (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    series_digest text NOT NULL,
    snapshot_revision bigint NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    body text NOT NULL,
    CONSTRAINT billium_usage_aggregate_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_usage_aggregate_id_check CHECK ((id ~ '^agg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_usage_aggregate_series_digest_check CHECK ((series_digest ~ '^sha256:[0-9a-f]{64}$'::text)),
    CONSTRAINT billium_usage_aggregate_snapshot_revision_check CHECK ((snapshot_revision > 0))
);

ALTER TABLE ONLY billing_public.billium_usage_aggregate FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_fact; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_fact (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    receipt_id text NOT NULL COLLATE pg_catalog."C",
    source text NOT NULL COLLATE pg_catalog."C",
    fact_id text NOT NULL COLLATE pg_catalog."C",
    revision bigint NOT NULL,
    original bytea NOT NULL,
    scaled_quantity numeric(33,0),
    body text NOT NULL,
    attribution_snapshot text NOT NULL,
    metric_ref text GENERATED ALWAYS AS (((body)::jsonb ->> 'metricRef'::text)) STORED,
    metric_version text GENERATED ALWAYS AS (((body)::jsonb ->> 'metricVersion'::text)) STORED,
    event_at timestamp with time zone GENERATED ALWAYS AS (billing_public.billium_parse_utc_iso8601(((body)::jsonb ->> 'eventAt'::text))) STORED,
    CONSTRAINT billium_usage_fact_attribution_snapshot_check CHECK ((jsonb_typeof((attribution_snapshot)::jsonb) = 'object'::text)),
    CONSTRAINT billium_usage_fact_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_usage_fact_id_check CHECK ((id ~ '^usg_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_usage_fact_revision_check CHECK (((revision >= 1) AND (revision <= '9007199254740991'::bigint))),
    CONSTRAINT billium_usage_fact_scaled_quantity_check CHECK ((scaled_quantity >= (0)::numeric))
);

ALTER TABLE ONLY billing_public.billium_usage_fact FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_source_completeness; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_source_completeness (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    source_ref text NOT NULL COLLATE pg_catalog."C",
    evidence_seq bigint NOT NULL,
    body text NOT NULL,
    range_start_micros bigint GENERATED ALWAYS AS (
CASE
    WHEN ((((body)::jsonb ->> 'rangeStartMicros'::text) COLLATE "C") ~ '^-?[0-9]{1,19}$'::text) THEN
    CASE
        WHEN (((((body)::jsonb ->> 'rangeStartMicros'::text))::numeric >= ('-9223372036854775808'::bigint)::numeric) AND ((((body)::jsonb ->> 'rangeStartMicros'::text))::numeric <= ('9223372036854775807'::bigint)::numeric)) THEN (((body)::jsonb ->> 'rangeStartMicros'::text))::bigint
        ELSE NULL::bigint
    END
    ELSE NULL::bigint
END) STORED,
    range_end_micros bigint GENERATED ALWAYS AS (
CASE
    WHEN ((((body)::jsonb ->> 'rangeEndMicros'::text) COLLATE "C") ~ '^-?[0-9]{1,19}$'::text) THEN
    CASE
        WHEN (((((body)::jsonb ->> 'rangeEndMicros'::text))::numeric >= ('-9223372036854775808'::bigint)::numeric) AND ((((body)::jsonb ->> 'rangeEndMicros'::text))::numeric <= ('9223372036854775807'::bigint)::numeric)) THEN (((body)::jsonb ->> 'rangeEndMicros'::text))::bigint
        ELSE NULL::bigint
    END
    ELSE NULL::bigint
END) STORED,
    CONSTRAINT billium_usage_source_completeness_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_usage_source_completeness_evidence_seq_check CHECK (((evidence_seq >= 1) AND (evidence_seq <= '9007199254740991'::bigint))),
    CONSTRAINT billium_usage_source_completeness_id_check CHECK ((id ~ '^usc_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text))
);

ALTER TABLE ONLY billing_public.billium_usage_source_completeness FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_source_finality_contract; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_source_finality_contract (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) CONSTRAINT billium_usage_source_finality_contrac_installation_ref_not_null NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    contract_ref text NOT NULL COLLATE pg_catalog."C",
    version bigint NOT NULL,
    body text NOT NULL,
    CONSTRAINT billium_usage_source_finality_contract_body_check CHECK ((jsonb_typeof((body)::jsonb) = 'object'::text)),
    CONSTRAINT billium_usage_source_finality_contract_id_check CHECK ((id ~ '^usf_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_usage_source_finality_contract_version_check CHECK ((version > 0))
);

ALTER TABLE ONLY billing_public.billium_usage_source_finality_contract FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_source_head; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_source_head (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    source_ref text NOT NULL COLLATE pg_catalog."C",
    row_version bigint DEFAULT 1 NOT NULL,
    CONSTRAINT billium_usage_source_head_id_check CHECK ((id ~ '^ush_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_usage_source_head_row_version_check CHECK ((row_version > 0))
);

ALTER TABLE ONLY billing_public.billium_usage_source_head FORCE ROW LEVEL SECURITY;


--
-- Name: billium_usage_stream; Type: TABLE; Schema: billing_public; Owner: -
--

CREATE TABLE billing_public.billium_usage_stream (
    id text NOT NULL COLLATE pg_catalog."C",
    tenant_id billing_public.billium_tenant_id DEFAULT current_setting('billium.tenant_id'::text) NOT NULL,
    installation_ref text DEFAULT current_setting('billium.installation_ref'::text) NOT NULL,
    seller_ref text DEFAULT current_setting('billium.seller_ref'::text) NOT NULL,
    environment text DEFAULT current_setting('billium.environment'::text) NOT NULL,
    commercial_basis_ref text NOT NULL,
    mode text NOT NULL,
    normalization_ref text NOT NULL,
    CONSTRAINT billium_usage_stream_id_check CHECK ((id ~ '^ust_[0-7][0-9A-HJKMNP-TV-Z]{25}$'::text)),
    CONSTRAINT billium_usage_stream_mode_check CHECK ((mode = ANY (ARRAY['gross_usage'::text, 'normalized_net_billable'::text])))
);

ALTER TABLE ONLY billing_public.billium_usage_stream FORCE ROW LEVEL SECURITY;


--
-- Name: billium_accounting_ack_admission billium_accounting_ack_admission_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_admission
    ADD CONSTRAINT billium_accounting_ack_admission_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber);


--
-- Name: billium_accounting_ack billium_accounting_ack_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack
    ADD CONSTRAINT billium_accounting_ack_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber);


--
-- Name: billium_accounting_ack_receipt billium_accounting_ack_receipt_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_receipt
    ADD CONSTRAINT billium_accounting_ack_receipt_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber, attempt_ref);


--
-- Name: billium_accounting_ack_transition billium_accounting_ack_transi_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_transition
    ADD CONSTRAINT billium_accounting_ack_transi_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, subscriber, action, next_generation);


--
-- Name: billium_accounting_ack_transition billium_accounting_ack_transition_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_transition
    ADD CONSTRAINT billium_accounting_ack_transition_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, subscriber, operation_ref);


--
-- Name: billium_accounting_fact billium_accounting_fact_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_fact
    ADD CONSTRAINT billium_accounting_fact_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_accounting_fact billium_accounting_fact_tenant_id_installation_ref_seller__key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_fact
    ADD CONSTRAINT billium_accounting_fact_tenant_id_installation_ref_seller__key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_fact_ref);


--
-- Name: billium_accounting_fact billium_accounting_fact_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_fact
    ADD CONSTRAINT billium_accounting_fact_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_allocation billium_allocation_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_pkey PRIMARY KEY (id);


--
-- Name: billium_allocation billium_allocation_posted_seq_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_posted_seq_key UNIQUE (posted_seq);


--
-- Name: billium_allocation billium_allocation_receipt_id_part_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_receipt_id_part_key UNIQUE (receipt_id, part);


--
-- Name: billium_allocation billium_allocation_reverses_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_reverses_id_key UNIQUE (reverses_id);


--
-- Name: billium_allocation billium_allocation_tenant_id_installation_ref_seller_ref_en_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_tenant_id_installation_ref_seller_ref_en_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, entry_ref);


--
-- Name: billium_authority_cutover billium_authority_cutover_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_authority_cutover
    ADD CONSTRAINT billium_authority_cutover_pkey PRIMARY KEY (tenant_id, installation_ref, source_epoch, phase);


--
-- Name: billium_authority_route billium_authority_route_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_authority_route
    ADD CONSTRAINT billium_authority_route_pkey PRIMARY KEY (id);


--
-- Name: billium_authority_route billium_authority_route_tenant_id_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_authority_route
    ADD CONSTRAINT billium_authority_route_tenant_id_id_key UNIQUE (tenant_id, id);


--
-- Name: billium_authority_route billium_authority_route_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_authority_route
    ADD CONSTRAINT billium_authority_route_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, owner_namespace);


--
-- Name: billium_balance_checkpoint billium_balance_checkpoint_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_balance_checkpoint
    ADD CONSTRAINT billium_balance_checkpoint_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_collection_authorization billium_collection_authorizat_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authorizat_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, operation_ref);


--
-- Name: billium_collection_authorization billium_collection_authorizat_tenant_id_installation_ref_s_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authorizat_tenant_id_installation_ref_s_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_authorization billium_collection_authorizat_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authorizat_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, intent_ref);


--
-- Name: billium_collection_authorization billium_collection_authorization_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authorization_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_charge billium_collection_charge_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_charge
    ADD CONSTRAINT billium_collection_charge_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_consent_binding billium_collection_consent_bi_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_consent_binding
    ADD CONSTRAINT billium_collection_consent_bi_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, consent_ref, consent_version);


--
-- Name: billium_collection_consent_binding billium_collection_consent_binding_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_consent_binding
    ADD CONSTRAINT billium_collection_consent_binding_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_consent_guard billium_collection_consent_gu_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_consent_guard
    ADD CONSTRAINT billium_collection_consent_gu_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, consent_ref);


--
-- Name: billium_collection_consent_guard billium_collection_consent_guard_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_consent_guard
    ADD CONSTRAINT billium_collection_consent_guard_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_dispatch_permit billium_collection_dispatch_permit_attempt_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit
    ADD CONSTRAINT billium_collection_dispatch_permit_attempt_ref_key UNIQUE (attempt_ref);


--
-- Name: billium_collection_dispatch_permit billium_collection_dispatch_permit_authorization_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit
    ADD CONSTRAINT billium_collection_dispatch_permit_authorization_ref_key UNIQUE (authorization_ref);


--
-- Name: billium_collection_dispatch_permit billium_collection_dispatch_permit_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit
    ADD CONSTRAINT billium_collection_dispatch_permit_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_dunning_case billium_collection_dunning_ca_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_case
    ADD CONSTRAINT billium_collection_dunning_ca_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_dunning_case billium_collection_dunning_ca_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_case
    ADD CONSTRAINT billium_collection_dunning_ca_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, obligation_ref);


--
-- Name: billium_collection_dunning_case billium_collection_dunning_case_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_case
    ADD CONSTRAINT billium_collection_dunning_case_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_dunning_policy billium_collection_dunning_po_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_policy
    ADD CONSTRAINT billium_collection_dunning_po_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_dunning_policy billium_collection_dunning_po_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_policy
    ADD CONSTRAINT billium_collection_dunning_po_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, policy_ref, version);


--
-- Name: billium_collection_dunning_policy billium_collection_dunning_policy_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_policy
    ADD CONSTRAINT billium_collection_dunning_policy_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_guard_tombstone billium_collection_guard_tomb_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_guard_tombstone
    ADD CONSTRAINT billium_collection_guard_tomb_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, consent_ref, guard_revision);


--
-- Name: billium_collection_guard_tombstone billium_collection_guard_tombstone_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_guard_tombstone
    ADD CONSTRAINT billium_collection_guard_tombstone_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_recurring_owner billium_collection_recurring__tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_recurring_owner
    ADD CONSTRAINT billium_collection_recurring__tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, agreement_ref, component_ref);


--
-- Name: billium_collection_recurring_owner billium_collection_recurring_owner_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_recurring_owner
    ADD CONSTRAINT billium_collection_recurring_owner_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_refund_route billium_collection_refund_route_authorization_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_refund_route
    ADD CONSTRAINT billium_collection_refund_route_authorization_ref_key UNIQUE (authorization_ref);


--
-- Name: billium_collection_refund_route billium_collection_refund_route_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_refund_route
    ADD CONSTRAINT billium_collection_refund_route_pkey PRIMARY KEY (id);


--
-- Name: billium_collection_refund_route billium_collection_refund_route_reservation_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_refund_route
    ADD CONSTRAINT billium_collection_refund_route_reservation_ref_key UNIQUE (reservation_ref);


--
-- Name: billium_collection_step billium_collection_step_case_id_step_no_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_step
    ADD CONSTRAINT billium_collection_step_case_id_step_no_key UNIQUE (case_id, step_no);


--
-- Name: billium_collection_step billium_collection_step_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_step
    ADD CONSTRAINT billium_collection_step_pkey PRIMARY KEY (id);


--
-- Name: billium_customer_credit billium_customer_credit_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_customer_credit
    ADD CONSTRAINT billium_customer_credit_pkey PRIMARY KEY (id);


--
-- Name: billium_customer_credit billium_customer_credit_tenant_id_installation_ref_seller__key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_customer_credit
    ADD CONSTRAINT billium_customer_credit_tenant_id_installation_ref_seller__key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_ref);


--
-- Name: billium_customer_credit billium_customer_credit_tenant_id_installation_ref_seller__key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_customer_credit
    ADD CONSTRAINT billium_customer_credit_tenant_id_installation_ref_seller__key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_customer_credit billium_customer_credit_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_customer_credit
    ADD CONSTRAINT billium_customer_credit_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, credit_ref);


--
-- Name: billium_document_delivery_history billium_document_delivery_history_attempt_id_version_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery_history
    ADD CONSTRAINT billium_document_delivery_history_attempt_id_version_key UNIQUE (attempt_id, version);


--
-- Name: billium_document_delivery_history billium_document_delivery_history_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery_history
    ADD CONSTRAINT billium_document_delivery_history_pkey PRIMARY KEY (id);


--
-- Name: billium_document_delivery billium_document_delivery_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery
    ADD CONSTRAINT billium_document_delivery_pkey PRIMARY KEY (id);


--
-- Name: billium_document_delivery billium_document_delivery_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery
    ADD CONSTRAINT billium_document_delivery_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_finalization billium_document_finalization_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_finalization
    ADD CONSTRAINT billium_document_finalization_pkey PRIMARY KEY (id);


--
-- Name: billium_document_finalization billium_document_finalization_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_finalization
    ADD CONSTRAINT billium_document_finalization_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id, approved_snapshot_digest);


--
-- Name: billium_document_legal billium_document_legal_billium_legal_doc_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_billium_legal_doc_id_key UNIQUE (billium_legal_doc_id);


--
-- Name: billium_document_legal billium_document_legal_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_pkey PRIMARY KEY (id);


--
-- Name: billium_document_legal billium_document_legal_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller_r_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller_r_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, document_type, economic_ref, document_revision);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller_r_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller_r_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, legal_number);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller_re_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller_re_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_number_journal billium_document_number_journ_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_number_journal
    ADD CONSTRAINT billium_document_number_journ_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, series_ref, period_key, sequence_number);


--
-- Name: billium_document_number_journal billium_document_number_journal_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_number_journal
    ADD CONSTRAINT billium_document_number_journal_pkey PRIMARY KEY (document_id);


--
-- Name: billium_document_profile billium_document_profile_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_profile
    ADD CONSTRAINT billium_document_profile_pkey PRIMARY KEY (id);


--
-- Name: billium_document_profile billium_document_profile_tenant_id_installation_ref_seller__key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_profile
    ADD CONSTRAINT billium_document_profile_tenant_id_installation_ref_seller__key UNIQUE (tenant_id, installation_ref, seller_ref, environment, profile_ref, version);


--
-- Name: billium_document_render_blob billium_document_render_blob_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_blob
    ADD CONSTRAINT billium_document_render_blob_pkey PRIMARY KEY (id);


--
-- Name: billium_document_render_blob billium_document_render_blob_request_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_blob
    ADD CONSTRAINT billium_document_render_blob_request_id_key UNIQUE (request_id);


--
-- Name: billium_document_render_blob billium_document_render_blob_tenant_id_installation_ref_sel_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_blob
    ADD CONSTRAINT billium_document_render_blob_tenant_id_installation_ref_sel_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, request_id);


--
-- Name: billium_document_render_diagnostic billium_document_render_diagnostic_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_diagnostic
    ADD CONSTRAINT billium_document_render_diagnostic_pkey PRIMARY KEY (request_id);


--
-- Name: billium_document_render_request billium_document_render_reque_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_request
    ADD CONSTRAINT billium_document_render_reque_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, render_key_digest);


--
-- Name: billium_document_render_request billium_document_render_reque_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_request
    ADD CONSTRAINT billium_document_render_reque_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_render_request billium_document_render_request_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_request
    ADD CONSTRAINT billium_document_render_request_pkey PRIMARY KEY (id);


--
-- Name: billium_document_replacement billium_document_replacement_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_replacement
    ADD CONSTRAINT billium_document_replacement_pkey PRIMARY KEY (original_id);


--
-- Name: billium_document_replacement billium_document_replacement_replacement_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_replacement
    ADD CONSTRAINT billium_document_replacement_replacement_id_key UNIQUE (replacement_id);


--
-- Name: billium_document_series billium_document_series_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_series
    ADD CONSTRAINT billium_document_series_pkey PRIMARY KEY (id);


--
-- Name: billium_document_series billium_document_series_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_series
    ADD CONSTRAINT billium_document_series_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, series_ref, period_key);


--
-- Name: billium_document_storage billium_document_storage_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_storage
    ADD CONSTRAINT billium_document_storage_pkey PRIMARY KEY (id);


--
-- Name: billium_document_storage billium_document_storage_request_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_storage
    ADD CONSTRAINT billium_document_storage_request_id_key UNIQUE (request_id);


--
-- Name: billium_execution_attempt billium_execution_attempt_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_attempt billium_execution_attempt_tenant_id_installation_ref_selle_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_tenant_id_installation_ref_selle_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_attempt billium_execution_attempt_tenant_id_installation_ref_selle_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_tenant_id_installation_ref_selle_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_attempt billium_execution_attempt_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, operation_ref);


--
-- Name: billium_execution_callback_material billium_execution_callback_ma_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_material
    ADD CONSTRAINT billium_execution_callback_ma_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, root_ref, source_lineage, source_sequence);


--
-- Name: billium_execution_callback_material billium_execution_callback_ma_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_material
    ADD CONSTRAINT billium_execution_callback_ma_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, operation_ref, provider_revision);


--
-- Name: billium_execution_callback_material billium_execution_callback_material_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_material
    ADD CONSTRAINT billium_execution_callback_material_pkey PRIMARY KEY (evidence_ref);


--
-- Name: billium_execution_callback_quarantine billium_execution_callback_quarantine_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_quarantine
    ADD CONSTRAINT billium_execution_callback_quarantine_pkey PRIMARY KEY (evidence_ref);


--
-- Name: billium_execution_capacity billium_execution_capacity_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_capacity
    ADD CONSTRAINT billium_execution_capacity_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_capacity billium_execution_capacity_tenant_id_installation_ref_selle_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_capacity
    ADD CONSTRAINT billium_execution_capacity_tenant_id_installation_ref_selle_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace);


--
-- Name: billium_execution_cash_effect billium_execution_cash_effect_attempt_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_cash_effect
    ADD CONSTRAINT billium_execution_cash_effect_attempt_ref_key UNIQUE (attempt_ref);


--
-- Name: billium_execution_cash_effect billium_execution_cash_effect_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_cash_effect
    ADD CONSTRAINT billium_execution_cash_effect_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_cash_effect billium_execution_cash_effect_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_cash_effect
    ADD CONSTRAINT billium_execution_cash_effect_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, driver_ref, account_ref, stable_effect_id);


--
-- Name: billium_execution_hold_resolution billium_execution_hold_resolution_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_hold_resolution
    ADD CONSTRAINT billium_execution_hold_resolution_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, namespace, resolution_ref);


--
-- Name: billium_execution_invoice_binding billium_execution_invoice_binding_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_invoice_binding
    ADD CONSTRAINT billium_execution_invoice_binding_pkey PRIMARY KEY (reservation_ref);


--
-- Name: billium_execution_merchant_revision billium_execution_merchant_re_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_merchant_revision
    ADD CONSTRAINT billium_execution_merchant_re_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref);


--
-- Name: billium_execution_merchant_revision billium_execution_merchant_revision_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_merchant_revision
    ADD CONSTRAINT billium_execution_merchant_revision_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_original_replay billium_execution_original_re_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_re_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, approval_ref);


--
-- Name: billium_execution_original_replay billium_execution_original_replay_attempt_ref_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_replay_attempt_ref_id_key UNIQUE (attempt_ref, id);


--
-- Name: billium_execution_original_replay billium_execution_original_replay_attempt_ref_review_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_replay_attempt_ref_review_ref_key UNIQUE (attempt_ref, review_ref);


--
-- Name: billium_execution_original_replay billium_execution_original_replay_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_replay_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_provider_evidence billium_execution_provider_ev_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_provider_evidence
    ADD CONSTRAINT billium_execution_provider_ev_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_provider_evidence billium_execution_provider_evidence_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_provider_evidence
    ADD CONSTRAINT billium_execution_provider_evidence_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_recon_page billium_execution_recon_page_attempt_ref_archive_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_recon_page
    ADD CONSTRAINT billium_execution_recon_page_attempt_ref_archive_ref_key UNIQUE (attempt_ref, archive_ref);


--
-- Name: billium_execution_recon_page billium_execution_recon_page_attempt_ref_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_recon_page
    ADD CONSTRAINT billium_execution_recon_page_attempt_ref_id_key UNIQUE (attempt_ref, id);


--
-- Name: billium_execution_recon_page billium_execution_recon_page_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_recon_page
    ADD CONSTRAINT billium_execution_recon_page_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_reservation billium_execution_reservation_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_reservation
    ADD CONSTRAINT billium_execution_reservation_pkey PRIMARY KEY (id);


--
-- Name: billium_execution_reservation billium_execution_reservation_tenant_id_installation_ref_s_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_reservation
    ADD CONSTRAINT billium_execution_reservation_tenant_id_installation_ref_s_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, operation_ref);


--
-- Name: billium_execution_reservation billium_execution_reservation_tenant_id_installation_ref_s_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_reservation
    ADD CONSTRAINT billium_execution_reservation_tenant_id_installation_ref_s_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_reservation billium_execution_reservation_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_reservation
    ADD CONSTRAINT billium_execution_reservation_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, source_context, intent_ref);


--
-- Name: billium_feed_bootstrap_lease billium_feed_bootstrap_lease_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_bootstrap_lease
    ADD CONSTRAINT billium_feed_bootstrap_lease_pkey PRIMARY KEY (id);


--
-- Name: billium_feed_bootstrap_lease billium_feed_bootstrap_lease_tenant_id_installation_ref_sel_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_bootstrap_lease
    ADD CONSTRAINT billium_feed_bootstrap_lease_tenant_id_installation_ref_sel_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, command_key);


--
-- Name: billium_feed_command_lease billium_feed_command_lease_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_command_lease
    ADD CONSTRAINT billium_feed_command_lease_pkey PRIMARY KEY (id);


--
-- Name: billium_feed_command_lease billium_feed_command_lease_tenant_id_lease_key_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_command_lease
    ADD CONSTRAINT billium_feed_command_lease_tenant_id_lease_key_key UNIQUE (tenant_id, lease_key);


--
-- Name: billium_feed_partition billium_feed_partition_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_partition
    ADD CONSTRAINT billium_feed_partition_pkey PRIMARY KEY (id);


--
-- Name: billium_feed_partition billium_feed_partition_tenant_id_installation_ref_seller_r_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_partition
    ADD CONSTRAINT billium_feed_partition_tenant_id_installation_ref_seller_r_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id, observation_scope);


--
-- Name: billium_feed_partition billium_feed_partition_tenant_id_installation_ref_seller_re_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_partition
    ADD CONSTRAINT billium_feed_partition_tenant_id_installation_ref_seller_re_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, channel, source_authority, partition_ref);


--
-- Name: billium_feed_subscription billium_feed_subscription_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_subscription
    ADD CONSTRAINT billium_feed_subscription_pkey PRIMARY KEY (id);


--
-- Name: billium_feed_subscription billium_feed_subscription_tenant_id_installation_ref_selle_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_subscription
    ADD CONSTRAINT billium_feed_subscription_tenant_id_installation_ref_selle_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_feed_subscription billium_feed_subscription_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_subscription
    ADD CONSTRAINT billium_feed_subscription_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, command_key);


--
-- Name: billium_financial_session billium_financial_session_epoch_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_financial_session
    ADD CONSTRAINT billium_financial_session_epoch_key UNIQUE (tenant_id, installation_ref, epoch);


--
-- Name: billium_financial_session billium_financial_session_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_financial_session
    ADD CONSTRAINT billium_financial_session_pkey PRIMARY KEY (id);


--
-- Name: billium_fiscal_evidence billium_fiscal_evidence_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_evidence
    ADD CONSTRAINT billium_fiscal_evidence_pkey PRIMARY KEY (id);


--
-- Name: billium_fiscal_evidence billium_fiscal_evidence_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_evidence
    ADD CONSTRAINT billium_fiscal_evidence_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, intent_ref, archive_ref);


--
-- Name: billium_fiscal_intent billium_fiscal_intent_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_intent
    ADD CONSTRAINT billium_fiscal_intent_pkey PRIMARY KEY (id);


--
-- Name: billium_fiscal_intent billium_fiscal_intent_tenant_id_installation_ref_seller_re_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_intent
    ADD CONSTRAINT billium_fiscal_intent_tenant_id_installation_ref_seller_re_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref, correction_revision);


--
-- Name: billium_fiscal_intent billium_fiscal_intent_tenant_id_installation_ref_seller_re_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_intent
    ADD CONSTRAINT billium_fiscal_intent_tenant_id_installation_ref_seller_re_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, external_id);


--
-- Name: billium_fiscal_intent billium_fiscal_intent_tenant_id_installation_ref_seller_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_intent
    ADD CONSTRAINT billium_fiscal_intent_tenant_id_installation_ref_seller_ref_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_fiscal_policy billium_fiscal_policy_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_policy
    ADD CONSTRAINT billium_fiscal_policy_pkey PRIMARY KEY (id);


--
-- Name: billium_fiscal_policy billium_fiscal_policy_tenant_id_installation_ref_seller_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_policy
    ADD CONSTRAINT billium_fiscal_policy_tenant_id_installation_ref_seller_ref_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, execution_profile, operation_kind, policy_version);


--
-- Name: billium_fiscal_projection billium_fiscal_projection_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_projection
    ADD CONSTRAINT billium_fiscal_projection_pkey PRIMARY KEY (id);


--
-- Name: billium_fiscal_projection billium_fiscal_projection_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_projection
    ADD CONSTRAINT billium_fiscal_projection_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref, status);


--
-- Name: billium_history_archive billium_history_archive_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_history_archive
    ADD CONSTRAINT billium_history_archive_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id);


--
-- Name: billium_history_row billium_history_row_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_history_row
    ADD CONSTRAINT billium_history_row_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, source_installation, source_book, source_table, source_id, revision);


--
-- Name: billium_history_row billium_history_row_tenant_id_installation_ref_seller_ref_e_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_history_row
    ADD CONSTRAINT billium_history_row_tenant_id_installation_ref_seller_ref_e_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, alias, revision);


--
-- Name: billium_http_nonce billium_http_nonce_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_http_nonce
    ADD CONSTRAINT billium_http_nonce_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, nonce);


--
-- Name: billium_idempotency_receipt billium_idempotency_receipt_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_idempotency_receipt
    ADD CONSTRAINT billium_idempotency_receipt_pkey PRIMARY KEY (id);


--
-- Name: billium_idempotency_receipt billium_idempotency_receipt_tenant_id_installation_ref_sell_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_idempotency_receipt
    ADD CONSTRAINT billium_idempotency_receipt_tenant_id_installation_ref_sell_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_idempotency_receipt billium_idempotency_receipt_tenant_id_seller_ref_environmen_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_idempotency_receipt
    ADD CONSTRAINT billium_idempotency_receipt_tenant_id_seller_ref_environmen_key UNIQUE (tenant_id, seller_ref, environment, command_kind, command_key);


--
-- Name: billium_inbox_conflict billium_inbox_conflict_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_conflict
    ADD CONSTRAINT billium_inbox_conflict_pkey PRIMARY KEY (inbox_id, conflicting_digest);


--
-- Name: billium_inbox_message billium_inbox_message_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_message
    ADD CONSTRAINT billium_inbox_message_pkey PRIMARY KEY (id);


--
-- Name: billium_inbox_message billium_inbox_message_tenant_id_installation_ref_seller_re_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_message
    ADD CONSTRAINT billium_inbox_message_tenant_id_installation_ref_seller_re_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id, observation_scope);


--
-- Name: billium_inbox_message billium_inbox_message_tenant_id_installation_ref_seller_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_message
    ADD CONSTRAINT billium_inbox_message_tenant_id_installation_ref_seller_ref_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, channel, source_authority, source_lineage, external_event_id);


--
-- Name: billium_installation_state billium_installation_state_installation_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_installation_state
    ADD CONSTRAINT billium_installation_state_installation_key UNIQUE (tenant_id, installation_ref);


--
-- Name: billium_installation_state billium_installation_state_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_installation_state
    ADD CONSTRAINT billium_installation_state_pkey PRIMARY KEY (id);


--
-- Name: billium_intent_binding billium_intent_binding_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_intent_binding
    ADD CONSTRAINT billium_intent_binding_pkey PRIMARY KEY (id);


--
-- Name: billium_intent_binding billium_intent_binding_route_id_command_key_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_intent_binding
    ADD CONSTRAINT billium_intent_binding_route_id_command_key_key UNIQUE (route_id, command_key);


--
-- Name: billium_intent_binding billium_intent_binding_route_id_operation_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_intent_binding
    ADD CONSTRAINT billium_intent_binding_route_id_operation_ref_key UNIQUE (route_id, operation_ref);


--
-- Name: billium_intent_binding billium_intent_binding_route_id_source_context_business_int_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_intent_binding
    ADD CONSTRAINT billium_intent_binding_route_id_source_context_business_int_key UNIQUE (route_id, source_context, business_intent_ref, is_refund);


--
-- Name: billium_invoice_issue_source billium_invoice_issue_source_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_issue_source
    ADD CONSTRAINT billium_invoice_issue_source_pkey PRIMARY KEY (id);


--
-- Name: billium_invoice_issue_source billium_invoice_issue_source_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_issue_source
    ADD CONSTRAINT billium_invoice_issue_source_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_invoice_line billium_invoice_line_invoice_id_position_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_line
    ADD CONSTRAINT billium_invoice_line_invoice_id_position_key UNIQUE (invoice_id, "position");


--
-- Name: billium_invoice_line billium_invoice_line_obligation_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_line
    ADD CONSTRAINT billium_invoice_line_obligation_id_key UNIQUE (obligation_id);


--
-- Name: billium_invoice_line billium_invoice_line_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_line
    ADD CONSTRAINT billium_invoice_line_pkey PRIMARY KEY (invoice_id, obligation_id);


--
-- Name: billium_invoice billium_invoice_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice
    ADD CONSTRAINT billium_invoice_pkey PRIMARY KEY (id);


--
-- Name: billium_invoice billium_invoice_tenant_id_installation_ref_seller_ref_envi_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice
    ADD CONSTRAINT billium_invoice_tenant_id_installation_ref_seller_ref_envi_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_invoice billium_invoice_tenant_id_installation_ref_seller_ref_envir_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice
    ADD CONSTRAINT billium_invoice_tenant_id_installation_ref_seller_ref_envir_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, invoice_ref);


--
-- Name: billium_ledger_origin billium_ledger_origin_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_ledger_origin
    ADD CONSTRAINT billium_ledger_origin_pkey PRIMARY KEY (id);


--
-- Name: billium_ledger_origin billium_ledger_origin_tenant_id_installation_ref_seller_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_ledger_origin
    ADD CONSTRAINT billium_ledger_origin_tenant_id_installation_ref_seller_ref_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, receipt_ref);


--
-- Name: billium_module_state billium_module_state_module_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_module_state
    ADD CONSTRAINT billium_module_state_module_key UNIQUE (tenant_id, installation_ref, module_id);


--
-- Name: billium_module_state billium_module_state_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_module_state
    ADD CONSTRAINT billium_module_state_pkey PRIMARY KEY (id);


--
-- Name: billium_module_transitions billium_module_transitions_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_module_transitions
    ADD CONSTRAINT billium_module_transitions_pkey PRIMARY KEY (id);


--
-- Name: billium_module_transitions billium_module_transitions_ref_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_module_transitions
    ADD CONSTRAINT billium_module_transitions_ref_key UNIQUE (tenant_id, transition_ref);


--
-- Name: billium_money_commit_log billium_money_commit_log_commit_no_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_money_commit_log
    ADD CONSTRAINT billium_money_commit_log_commit_no_key UNIQUE (commit_no);


--
-- Name: billium_money_commit_log billium_money_commit_log_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_money_commit_log
    ADD CONSTRAINT billium_money_commit_log_pkey PRIMARY KEY (receipt_id);


--
-- Name: billium_obligation billium_obligation_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_obligation
    ADD CONSTRAINT billium_obligation_pkey PRIMARY KEY (id);


--
-- Name: billium_obligation billium_obligation_tenant_id_installation_ref_seller_ref_e_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_obligation
    ADD CONSTRAINT billium_obligation_tenant_id_installation_ref_seller_ref_e_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, obligation_ref);


--
-- Name: billium_obligation billium_obligation_tenant_id_installation_ref_seller_ref_e_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_obligation
    ADD CONSTRAINT billium_obligation_tenant_id_installation_ref_seller_ref_e_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_obligation billium_obligation_tenant_id_installation_ref_seller_ref_en_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_obligation
    ADD CONSTRAINT billium_obligation_tenant_id_installation_ref_seller_ref_en_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, basis_ref);


--
-- Name: billium_observed_payment billium_observed_payment_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_observed_payment
    ADD CONSTRAINT billium_observed_payment_pkey PRIMARY KEY (id);


--
-- Name: billium_observed_payment billium_observed_payment_tenant_id_installation_ref_seller__key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_observed_payment
    ADD CONSTRAINT billium_observed_payment_tenant_id_installation_ref_seller__key UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_authority, operation_ref);


--
-- Name: billium_observed_payment billium_observed_payment_tenant_id_installation_ref_seller_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_observed_payment
    ADD CONSTRAINT billium_observed_payment_tenant_id_installation_ref_seller_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_opaque_receipt_lookup billium_opaque_receipt_lookup_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_opaque_receipt_lookup
    ADD CONSTRAINT billium_opaque_receipt_lookup_pkey PRIMARY KEY (receipt_id);


--
-- Name: billium_outbox_command billium_outbox_command_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_command
    ADD CONSTRAINT billium_outbox_command_pkey PRIMARY KEY (id);


--
-- Name: billium_outbox_command billium_outbox_command_tenant_id_installation_ref_seller_r_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_command
    ADD CONSTRAINT billium_outbox_command_tenant_id_installation_ref_seller_r_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, command_ref);


--
-- Name: billium_outbox_command billium_outbox_command_tenant_id_installation_ref_seller_re_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_command
    ADD CONSTRAINT billium_outbox_command_tenant_id_installation_ref_seller_re_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_outbox_delivery billium_outbox_delivery_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_delivery
    ADD CONSTRAINT billium_outbox_delivery_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment, message_id, destination_ref);


--
-- Name: billium_outbox_event billium_outbox_event_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_event
    ADD CONSTRAINT billium_outbox_event_pkey PRIMARY KEY (id);


--
-- Name: billium_outbox_event billium_outbox_event_tenant_id_installation_ref_seller_ref__key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_event
    ADD CONSTRAINT billium_outbox_event_tenant_id_installation_ref_seller_ref__key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_outbox_watermark billium_outbox_watermark_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_watermark
    ADD CONSTRAINT billium_outbox_watermark_pkey PRIMARY KEY (tenant_id, installation_ref, seller_ref, environment);


--
-- Name: billium_payment_revision billium_payment_revision_payment_id_revision_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_payment_revision
    ADD CONSTRAINT billium_payment_revision_payment_id_revision_key UNIQUE (payment_id, revision);


--
-- Name: billium_payment_revision billium_payment_revision_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_payment_revision
    ADD CONSTRAINT billium_payment_revision_pkey PRIMARY KEY (receipt_id);


--
-- Name: billium_pending_payment_observation billium_pending_payment_observation_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_pending_payment_observation
    ADD CONSTRAINT billium_pending_payment_observation_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_booked_charge billium_rating_booked_charge_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_booked_charge
    ADD CONSTRAINT billium_rating_booked_charge_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_booked_charge billium_rating_booked_charge_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_booked_charge
    ADD CONSTRAINT billium_rating_booked_charge_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_rating_booked_charge billium_rating_booked_charge_tenant_id_installation_ref_sel_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_booked_charge
    ADD CONSTRAINT billium_rating_booked_charge_tenant_id_installation_ref_sel_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, quote_id);


--
-- Name: billium_rating_price_version billium_rating_price_version_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_price_version
    ADD CONSTRAINT billium_rating_price_version_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_price_version billium_rating_price_version_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_price_version
    ADD CONSTRAINT billium_rating_price_version_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_rating_price_version billium_rating_price_version_tenant_id_installation_ref_sel_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_price_version
    ADD CONSTRAINT billium_rating_price_version_tenant_id_installation_ref_sel_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, price_ref, version);


--
-- Name: billium_rating_quote billium_rating_quote_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_quote
    ADD CONSTRAINT billium_rating_quote_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_quote billium_rating_quote_tenant_id_installation_ref_seller_ref__key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_quote
    ADD CONSTRAINT billium_rating_quote_tenant_id_installation_ref_seller_ref__key UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_rating_run billium_rating_run_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_run
    ADD CONSTRAINT billium_rating_run_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_run billium_rating_run_receipt_id_booking_part_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_run
    ADD CONSTRAINT billium_rating_run_receipt_id_booking_part_key UNIQUE (receipt_id, booking_part);


--
-- Name: billium_rating_run billium_rating_run_tenant_id_installation_ref_seller_ref_e_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_run
    ADD CONSTRAINT billium_rating_run_tenant_id_installation_ref_seller_ref_e_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, id);


--
-- Name: billium_rating_run billium_rating_run_tenant_id_installation_ref_seller_ref_en_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_run
    ADD CONSTRAINT billium_rating_run_tenant_id_installation_ref_seller_ref_en_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, occurrence_ref);


--
-- Name: billium_rating_tax_policy billium_rating_tax_policy_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_tax_policy
    ADD CONSTRAINT billium_rating_tax_policy_pkey PRIMARY KEY (id);


--
-- Name: billium_rating_tax_policy billium_rating_tax_policy_tenant_id_installation_ref_selle_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_tax_policy
    ADD CONSTRAINT billium_rating_tax_policy_tenant_id_installation_ref_selle_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, policy_ref, policy_version);


--
-- Name: billium_rating_tax_policy billium_rating_tax_policy_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_tax_policy
    ADD CONSTRAINT billium_rating_tax_policy_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, policy_ref, revision);


--
-- Name: billium_receivable_correction billium_receivable_correction_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correction_pkey PRIMARY KEY (receipt_id, part);


--
-- Name: billium_refund_comparison billium_refund_comparison_payment_id_basis_digest_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_comparison
    ADD CONSTRAINT billium_refund_comparison_payment_id_basis_digest_key UNIQUE (payment_id, basis_digest);


--
-- Name: billium_refund_comparison billium_refund_comparison_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_comparison
    ADD CONSTRAINT billium_refund_comparison_pkey PRIMARY KEY (receipt_id);


--
-- Name: billium_refund_hold billium_refund_hold_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_hold
    ADD CONSTRAINT billium_refund_hold_pkey PRIMARY KEY (id);


--
-- Name: billium_refund_hold billium_refund_hold_tenant_id_installation_ref_seller_ref_e_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_hold
    ADD CONSTRAINT billium_refund_hold_tenant_id_installation_ref_seller_ref_e_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_authority, payment_ref, operation_ref);


--
-- Name: billium_schedule_occurrence_amendment billium_schedule_occurrence_amendment_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence_amendment
    ADD CONSTRAINT billium_schedule_occurrence_amendment_pkey PRIMARY KEY (occurrence_id, revision);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_pkey PRIMARY KEY (id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_receipt_id_booking_part_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_receipt_id_booking_part_key UNIQUE (receipt_id, booking_part);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_revision_id_ordinal_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_revision_id_ordinal_key UNIQUE (revision_id, ordinal);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_sel_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_sel_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_sel_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_sel_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_sell_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_sell_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, occurrence_ref);


--
-- Name: billium_schedule_revision billium_schedule_revision_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_revision
    ADD CONSTRAINT billium_schedule_revision_pkey PRIMARY KEY (id);


--
-- Name: billium_schedule_revision billium_schedule_revision_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_revision
    ADD CONSTRAINT billium_schedule_revision_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_schedule_revision billium_schedule_revision_tenant_id_installation_ref_selle_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_revision
    ADD CONSTRAINT billium_schedule_revision_tenant_id_installation_ref_selle_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, schedule_ref, id);


--
-- Name: billium_schedule_revision billium_schedule_revision_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_revision
    ADD CONSTRAINT billium_schedule_revision_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, schedule_ref, revision);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_correc_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_correc_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, revision);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_correction_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_correction_pkey PRIMARY KEY (id);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_correction_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_correction_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_settlement_intent_closure billium_settlement_intent_closure_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent_closure
    ADD CONSTRAINT billium_settlement_intent_closure_pkey PRIMARY KEY (intent_id);


--
-- Name: billium_settlement_intent_closure billium_settlement_intent_closure_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent_closure
    ADD CONSTRAINT billium_settlement_intent_closure_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_settlement_intent billium_settlement_intent_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent
    ADD CONSTRAINT billium_settlement_intent_pkey PRIMARY KEY (id);


--
-- Name: billium_settlement_intent billium_settlement_intent_tenant_id_installation_ref_selle_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent
    ADD CONSTRAINT billium_settlement_intent_tenant_id_installation_ref_selle_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_settlement_intent billium_settlement_intent_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent
    ADD CONSTRAINT billium_settlement_intent_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, business_intent_ref);


--
-- Name: billium_settlement_target billium_settlement_target_intent_id_position_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_target
    ADD CONSTRAINT billium_settlement_target_intent_id_position_key UNIQUE (intent_id, "position");


--
-- Name: billium_settlement_target billium_settlement_target_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_target
    ADD CONSTRAINT billium_settlement_target_pkey PRIMARY KEY (intent_id, obligation_id);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_pkey PRIMARY KEY (id);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller_r_key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller_r_key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, base_occurrence_ref);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller_r_key2; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller_r_key2 UNIQUE (tenant_id, installation_ref, seller_ref, environment, overage_occurrence_ref);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller_re_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller_re_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, assignment_ref, period_start);


--
-- Name: billium_usage_aggregate billium_usage_aggregate_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_aggregate
    ADD CONSTRAINT billium_usage_aggregate_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_aggregate billium_usage_aggregate_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_aggregate
    ADD CONSTRAINT billium_usage_aggregate_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_usage_aggregate billium_usage_aggregate_tenant_id_installation_ref_seller__key1; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_aggregate
    ADD CONSTRAINT billium_usage_aggregate_tenant_id_installation_ref_seller__key1 UNIQUE (tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_usage_aggregate billium_usage_aggregate_tenant_id_installation_ref_seller_r_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_aggregate
    ADD CONSTRAINT billium_usage_aggregate_tenant_id_installation_ref_seller_r_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, series_digest, snapshot_revision);


--
-- Name: billium_usage_fact billium_usage_fact_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_fact
    ADD CONSTRAINT billium_usage_fact_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_fact billium_usage_fact_receipt_id_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_fact
    ADD CONSTRAINT billium_usage_fact_receipt_id_key UNIQUE (receipt_id);


--
-- Name: billium_usage_fact billium_usage_fact_tenant_id_installation_ref_seller_ref_en_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_fact
    ADD CONSTRAINT billium_usage_fact_tenant_id_installation_ref_seller_ref_en_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, source, fact_id, revision);


--
-- Name: billium_usage_source_completeness billium_usage_source_complete_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_completeness
    ADD CONSTRAINT billium_usage_source_complete_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_ref, evidence_seq);


--
-- Name: billium_usage_source_completeness billium_usage_source_completeness_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_completeness
    ADD CONSTRAINT billium_usage_source_completeness_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_source_finality_contract billium_usage_source_finality_contract_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_finality_contract
    ADD CONSTRAINT billium_usage_source_finality_contract_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_source_finality_contract billium_usage_source_finality_tenant_id_installation_ref_se_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_finality_contract
    ADD CONSTRAINT billium_usage_source_finality_tenant_id_installation_ref_se_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, contract_ref, version);


--
-- Name: billium_usage_source_head billium_usage_source_head_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_head
    ADD CONSTRAINT billium_usage_source_head_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_source_head billium_usage_source_head_tenant_id_installation_ref_seller_key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_head
    ADD CONSTRAINT billium_usage_source_head_tenant_id_installation_ref_seller_key UNIQUE (tenant_id, installation_ref, seller_ref, environment, source_ref);


--
-- Name: billium_usage_stream billium_usage_stream_pkey; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_stream
    ADD CONSTRAINT billium_usage_stream_pkey PRIMARY KEY (id);


--
-- Name: billium_usage_stream billium_usage_stream_tenant_id_installation_ref_seller_ref__key; Type: CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_stream
    ADD CONSTRAINT billium_usage_stream_tenant_id_installation_ref_seller_ref__key UNIQUE (tenant_id, installation_ref, seller_ref, environment, commercial_basis_ref);


--
-- Name: billium_accounting_fact_tenant_id_installation_ref_seller_r_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_accounting_fact_tenant_id_installation_ref_seller_r_idx ON billing_public.billium_accounting_fact USING btree (tenant_id, installation_ref, seller_ref, environment, aggregate_ref, fact_type);


--
-- Name: billium_allocation_obligation; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_allocation_obligation ON billing_public.billium_allocation USING btree (obligation_id, posted_seq);


--
-- Name: billium_allocation_payment; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_allocation_payment ON billing_public.billium_allocation USING btree (payment_id, posted_seq) WHERE (payment_id IS NOT NULL);


--
-- Name: billium_balance_checkpoint_tenant_id_installation_ref_selle_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_balance_checkpoint_tenant_id_installation_ref_selle_idx ON billing_public.billium_balance_checkpoint USING btree (tenant_id, installation_ref, seller_ref, environment, currency, cursor_seq);


--
-- Name: billium_collection_active_charge; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE UNIQUE INDEX billium_collection_active_charge ON billing_public.billium_collection_charge USING btree (case_id) WHERE (NOT completed);


--
-- Name: billium_collection_obligation; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_collection_obligation ON billing_public.billium_collection_authorization USING btree (tenant_id, installation_ref, seller_ref, environment, obligation_ref);


--
-- Name: billium_collection_period; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_collection_period ON billing_public.billium_collection_authorization USING btree (tenant_id, installation_ref, seller_ref, environment, consent_ref, currency, issued_at);


--
-- Name: billium_correction_invoice; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_correction_invoice ON billing_public.billium_receivable_correction USING btree (invoice_id, occurred_at, receipt_id);


--
-- Name: billium_correction_obligation; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_correction_obligation ON billing_public.billium_receivable_correction USING btree (obligation_id) WHERE (obligation_id IS NOT NULL);


--
-- Name: billium_correction_predecessor; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE UNIQUE INDEX billium_correction_predecessor ON billing_public.billium_schedule_usage_correction USING btree (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, (((body)::jsonb ->> 'predecessorBasisRef'::text)));


--
-- Name: billium_document_render_selector; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_document_render_selector ON billing_public.billium_document_render_request USING btree (tenant_id, installation_ref, seller_ref, environment, document_id, template_id, locale, requested_at DESC, id DESC);


--
-- Name: billium_execution_attempt_reservation_ref_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_execution_attempt_reservation_ref_idx ON billing_public.billium_execution_attempt USING btree (reservation_ref);


--
-- Name: billium_execution_callback_quarantine_op; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_execution_callback_quarantine_op ON billing_public.billium_execution_callback_quarantine USING btree (tenant_id, installation_ref, seller_ref, environment, namespace, operation_ref, recorded_at);


--
-- Name: billium_execution_invoice_binding_lookup; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_execution_invoice_binding_lookup ON billing_public.billium_execution_invoice_binding USING btree (tenant_id, installation_ref, seller_ref, environment, namespace, billing_account_ref, invoice_id, reservation_ref);


--
-- Name: billium_feed_bootstrap_active; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_feed_bootstrap_active ON billing_public.billium_feed_bootstrap_lease USING btree (tenant_id, installation_ref, seller_ref, environment, expires_at) WHERE (acknowledged_at IS NULL);


--
-- Name: billium_financial_session_one_live; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE UNIQUE INDEX billium_financial_session_one_live ON billing_public.billium_financial_session USING btree (tenant_id, installation_ref) WHERE (state = ANY (ARRAY['active'::text, 'sealing'::text]));


--
-- Name: billium_fiscal_correction_basis; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE UNIQUE INDEX billium_fiscal_correction_basis ON billing_public.billium_fiscal_intent USING btree (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref, (((body)::jsonb ->> 'correctionBasisRef'::text))) WHERE (((body)::jsonb ->> 'correctionBasisRef'::text) IS NOT NULL);


--
-- Name: billium_fiscal_intent_due_lookup; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_fiscal_intent_due_lookup ON billing_public.billium_fiscal_intent USING btree (tenant_id, installation_ref, seller_ref, environment, namespace, next_lookup_at, id) WHERE (state = ANY (ARRAY['submitted'::text, 'unknown'::text]));


--
-- Name: billium_http_nonce_expiry; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_http_nonce_expiry ON billing_public.billium_http_nonce USING btree (tenant_id, installation_ref, seller_ref, environment, expires_at);


--
-- Name: billium_inbox_dependencies; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_inbox_dependencies ON billing_public.billium_inbox_message USING btree (partition_id, operation_ref, operation_revision) WHERE (status = 'parked_dependency'::text);


--
-- Name: billium_inbox_parked; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_inbox_parked ON billing_public.billium_inbox_message USING btree (tenant_id, installation_ref, seller_ref, environment) WHERE (status = ANY (ARRAY['parked_gap'::text, 'parked_dependency'::text]));


--
-- Name: billium_inbox_partition_sequence; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE UNIQUE INDEX billium_inbox_partition_sequence ON billing_public.billium_inbox_message USING btree (partition_id, source_sequence) WHERE ((status <> 'quarantined'::text) OR (attempts > 0));


--
-- Name: billium_module_transitions_module; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_module_transitions_module ON billing_public.billium_module_transitions USING btree (tenant_id, installation_ref, module_id, to_generation);


--
-- Name: billium_obligation_due; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_obligation_due ON billing_public.billium_obligation USING btree (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, due_at, id) WHERE ((open_minor > 0) AND (due_at IS NOT NULL));


--
-- Name: billium_opaque_receipt_lookup_key; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_opaque_receipt_lookup_key ON billing_public.billium_opaque_receipt_lookup USING btree (tenant_id, installation_ref, seller_ref, environment, receipt_class, receipt_ref);


--
-- Name: billium_outbox_delivery_due; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_outbox_delivery_due ON billing_public.billium_outbox_delivery USING btree (tenant_id, installation_ref, seller_ref, environment, destination_ref, lane, available_at, message_id) WHERE (status = ANY (ARRAY['pending'::text, 'in_flight'::text]));


--
-- Name: billium_outbox_delivery_event; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_outbox_delivery_event ON billing_public.billium_outbox_delivery USING btree (event_id) WHERE (event_id IS NOT NULL);


--
-- Name: billium_outbox_delivery_open; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_outbox_delivery_open ON billing_public.billium_outbox_delivery USING btree (tenant_id, installation_ref, seller_ref, environment) WHERE (status <> 'delivered'::text);


--
-- Name: billium_outbox_event_cursor; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_outbox_event_cursor ON billing_public.billium_outbox_event USING btree (tenant_id, installation_ref, seller_ref, environment, tx_id, ordinal);


--
-- Name: billium_outbox_event_receipt; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_outbox_event_receipt ON billing_public.billium_outbox_event USING btree (receipt_id);


--
-- Name: billium_pending_payment_lookup; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_pending_payment_lookup ON billing_public.billium_pending_payment_observation USING btree (tenant_id, installation_ref, seller_ref, environment, source_authority, operation_ref);


--
-- Name: billium_refund_hold_payment; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_refund_hold_payment ON billing_public.billium_refund_hold USING btree (tenant_id, installation_ref, seller_ref, environment, payment_id, created_at, id);


--
-- Name: billium_refund_parent; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_refund_parent ON billing_public.billium_observed_payment USING btree (parent_id) WHERE (parent_id IS NOT NULL);


--
-- Name: billium_schedule_period_lookup; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_schedule_period_lookup ON billing_public.billium_schedule_occurrence USING btree (tenant_id, installation_ref, seller_ref, environment, component_ref, purpose, period_start);


--
-- Name: billium_usage_completeness_range_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_usage_completeness_range_idx ON billing_public.billium_usage_source_completeness USING btree (tenant_id, installation_ref, seller_ref, environment, source_ref, range_start_micros, range_end_micros);


--
-- Name: billium_usage_fact_metric_cols_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_usage_fact_metric_cols_idx ON billing_public.billium_usage_fact USING btree (tenant_id, installation_ref, seller_ref, environment, metric_ref, metric_version, source, fact_id, revision DESC);


--
-- Name: billium_usage_fact_metric_window_idx; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX billium_usage_fact_metric_window_idx ON billing_public.billium_usage_fact USING btree (tenant_id, installation_ref, seller_ref, environment, metric_ref, metric_version, event_at, source, fact_id, revision DESC);


--
-- Name: idx_billium_feed_command_lease_active_expiry; Type: INDEX; Schema: billing_public; Owner: -
--

CREATE INDEX idx_billium_feed_command_lease_active_expiry ON billing_public.billium_feed_command_lease USING btree (lease_until) WHERE (lease_token IS NOT NULL);


--
-- Name: billium_accounting_ack_receipt append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_accounting_ack_receipt FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_accounting_ack_transition append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_accounting_ack_transition FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_accounting_fact append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_accounting_fact FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_balance_checkpoint append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_balance_checkpoint FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_authorization append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_authorization FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_consent_binding append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_consent_binding FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_dispatch_permit append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_dispatch_permit FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_dunning_policy append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_dunning_policy FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_guard_tombstone append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_guard_tombstone FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_collection_refund_route append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_collection_refund_route FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_delivery append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_delivery FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_delivery_history append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_delivery_history FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_finalization append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_finalization FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_legal append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_legal FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_number_journal append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_number_journal FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_profile append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_profile FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_render_blob append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_render_blob FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_render_diagnostic append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_render_diagnostic FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_render_request append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_render_request FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_document_replacement append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_document_replacement FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_callback_material append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_callback_material FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_callback_quarantine append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_callback_quarantine FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_cash_effect append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_cash_effect FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_hold_resolution append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_hold_resolution FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_invoice_binding append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_invoice_binding FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_merchant_revision append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_merchant_revision FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_original_replay append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_original_replay FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_provider_evidence append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_provider_evidence FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_recon_page append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_recon_page FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_execution_reservation append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_execution_reservation FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_inbox_conflict append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_inbox_conflict FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_money_commit_log append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_money_commit_log FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_outbox_command append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_outbox_command FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_rating_booked_charge append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_rating_booked_charge FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_rating_price_version append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_rating_price_version FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_rating_run append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_rating_run FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_rating_tax_policy append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_rating_tax_policy FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_schedule_occurrence append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_schedule_occurrence FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_schedule_occurrence_amendment append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_schedule_occurrence_amendment FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_schedule_revision append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_schedule_revision FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_schedule_usage_correction append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_schedule_usage_correction FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_sponsored_slot append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_sponsored_slot FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_usage_aggregate append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_usage_aggregate FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_usage_fact append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_usage_fact FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_usage_source_completeness append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_usage_source_completeness FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_usage_source_finality_contract append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_usage_source_finality_contract FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_usage_stream append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER append_only BEFORE DELETE OR UPDATE ON billing_public.billium_usage_stream FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_idempotency_receipt billium_append_money_commit; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_append_money_commit AFTER UPDATE OF outcome ON billing_public.billium_idempotency_receipt FOR EACH ROW WHEN (((new.outcome = 'accepted'::text) AND (new.session_epoch IS NOT NULL))) EXECUTE FUNCTION billing_public.billium_append_money_commit();


--
-- Name: billium_financial_session billium_financial_session_guard; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_financial_session_guard BEFORE INSERT OR DELETE OR UPDATE ON billing_public.billium_financial_session FOR EACH ROW EXECUTE FUNCTION billing_public.billium_financial_session_guard();


--
-- Name: billium_idempotency_receipt billium_index_opaque_receipt; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_index_opaque_receipt AFTER INSERT OR UPDATE OF outcome ON billing_public.billium_idempotency_receipt FOR EACH ROW WHEN ((new.outcome = 'accepted'::text)) EXECUTE FUNCTION billing_public.billium_index_opaque_receipt();


--
-- Name: billium_intent_binding billium_intent_binding_append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_intent_binding_append_only BEFORE DELETE OR UPDATE ON billing_public.billium_intent_binding FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_module_state billium_module_state_guard; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_module_state_guard BEFORE DELETE OR UPDATE ON billing_public.billium_module_state FOR EACH ROW EXECUTE FUNCTION billing_public.billium_module_state_guard();


--
-- Name: billium_module_transitions billium_module_transitions_append_only; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_module_transitions_append_only BEFORE DELETE OR UPDATE ON billing_public.billium_module_transitions FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_idempotency_receipt billium_receipt_guard; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER billium_receipt_guard BEFORE DELETE OR UPDATE ON billing_public.billium_idempotency_receipt FOR EACH ROW EXECUTE FUNCTION billing_public.billium_receipt_guard();


--
-- Name: billium_invoice freeze_invoice; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER freeze_invoice BEFORE INSERT OR UPDATE ON billing_public.billium_invoice FOR EACH ROW EXECUTE FUNCTION billing_public.billium_freeze_invoice();


--
-- Name: billium_outbox_event guard_event_prune; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER guard_event_prune BEFORE DELETE ON billing_public.billium_outbox_event FOR EACH ROW EXECUTE FUNCTION billing_public.billium_guard_event_prune();


--
-- Name: billium_refund_hold guard_refund_hold_transition; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER guard_refund_hold_transition BEFORE DELETE OR UPDATE ON billing_public.billium_refund_hold FOR EACH ROW EXECUTE FUNCTION billing_public.billium_guard_refund_hold_transition();


--
-- Name: billium_outbox_event immutable_event; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER immutable_event BEFORE UPDATE ON billing_public.billium_outbox_event FOR EACH ROW EXECUTE FUNCTION billing_public.billium_append_only();


--
-- Name: billium_allocation post_allocation; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER post_allocation BEFORE INSERT ON billing_public.billium_allocation FOR EACH ROW EXECUTE FUNCTION billing_public.billium_post_allocation();


--
-- Name: billium_invoice_line require_draft_line; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER require_draft_line BEFORE INSERT ON billing_public.billium_invoice_line FOR EACH ROW EXECUTE FUNCTION billing_public.billium_require_draft_line();


--
-- Name: billium_invoice_line require_draft_line_update; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER require_draft_line_update BEFORE UPDATE ON billing_public.billium_invoice_line FOR EACH ROW EXECUTE FUNCTION billing_public.billium_require_draft_line();


--
-- Name: billium_inbox_message track_pending_payment; Type: TRIGGER; Schema: billing_public; Owner: -
--

CREATE TRIGGER track_pending_payment AFTER INSERT OR UPDATE OF status ON billing_public.billium_inbox_message FOR EACH ROW WHEN ((new.channel = 'payment.observation'::text)) EXECUTE FUNCTION billing_public.billium_track_pending_payment();


--
-- Name: billium_accounting_ack_receipt billium_accounting_ack_recei_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_receipt
    ADD CONSTRAINT billium_accounting_ack_recei_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, accepted_seq) REFERENCES billing_public.billium_accounting_fact(tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_accounting_ack_receipt billium_accounting_ack_receip_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_receipt
    ADD CONSTRAINT billium_accounting_ack_receip_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, requested_seq) REFERENCES billing_public.billium_accounting_fact(tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_accounting_ack billium_accounting_ack_tenant_id_installation_ref_seller_r_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack
    ADD CONSTRAINT billium_accounting_ack_tenant_id_installation_ref_seller_r_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, through_seq) REFERENCES billing_public.billium_accounting_fact(tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_accounting_ack_transition billium_accounting_ack_transi_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_ack_transition
    ADD CONSTRAINT billium_accounting_ack_transi_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, subscriber) REFERENCES billing_public.billium_accounting_ack_admission(tenant_id, installation_ref, seller_ref, environment, subscriber);


--
-- Name: billium_accounting_fact billium_accounting_fact_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_fact
    ADD CONSTRAINT billium_accounting_fact_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_accounting_fact billium_accounting_fact_tenant_id_installation_ref_seller_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_accounting_fact
    ADD CONSTRAINT billium_accounting_fact_tenant_id_installation_ref_seller_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, original_fact_ref) REFERENCES billing_public.billium_accounting_fact(tenant_id, installation_ref, seller_ref, environment, source_fact_ref);


--
-- Name: billium_allocation billium_allocation_reverses_id_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_reverses_id_fkey FOREIGN KEY (reverses_id) REFERENCES billing_public.billium_allocation(id);


--
-- Name: billium_allocation billium_allocation_tenant_id_installation_ref_seller_ref__fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_tenant_id_installation_ref_seller_ref__fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, obligation_id) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_allocation billium_allocation_tenant_id_installation_ref_seller_ref__fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_tenant_id_installation_ref_seller_ref__fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, payment_id) REFERENCES billing_public.billium_observed_payment(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_allocation billium_allocation_tenant_id_installation_ref_seller_ref__fkey3; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_tenant_id_installation_ref_seller_ref__fkey3 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, credit_id) REFERENCES billing_public.billium_customer_credit(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_allocation billium_allocation_tenant_id_installation_ref_seller_ref_e_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_allocation
    ADD CONSTRAINT billium_allocation_tenant_id_installation_ref_seller_ref_e_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_authority_cutover billium_authority_cutover_tenant_id_installation_ref_sourc_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_authority_cutover
    ADD CONSTRAINT billium_authority_cutover_tenant_id_installation_ref_sourc_fkey FOREIGN KEY (tenant_id, installation_ref, source_epoch) REFERENCES billing_public.billium_financial_session(tenant_id, installation_ref, epoch);


--
-- Name: billium_balance_checkpoint billium_balance_checkpoint_tenant_id_installation_ref_sell_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_balance_checkpoint
    ADD CONSTRAINT billium_balance_checkpoint_tenant_id_installation_ref_sell_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, cursor_seq) REFERENCES billing_public.billium_accounting_fact(tenant_id, installation_ref, seller_ref, environment, cursor_seq);


--
-- Name: billium_collection_authorization billium_collection_authoriza_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authoriza_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, obligation_ref) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, obligation_ref);


--
-- Name: billium_collection_authorization billium_collection_authoriza_tenant_id_installation_ref_s_fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authoriza_tenant_id_installation_ref_s_fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, intent_ref) REFERENCES billing_public.billium_settlement_intent(tenant_id, installation_ref, seller_ref, environment, business_intent_ref);


--
-- Name: billium_collection_authorization billium_collection_authorizat_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_authorization
    ADD CONSTRAINT billium_collection_authorizat_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, consent_ref) REFERENCES billing_public.billium_collection_consent_guard(tenant_id, installation_ref, seller_ref, environment, consent_ref);


--
-- Name: billium_collection_charge billium_collection_charge_tenant_id_installation_ref_sell_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_charge
    ADD CONSTRAINT billium_collection_charge_tenant_id_installation_ref_sell_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, case_id) REFERENCES billing_public.billium_collection_dunning_case(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_charge billium_collection_charge_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_charge
    ADD CONSTRAINT billium_collection_charge_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, id) REFERENCES billing_public.billium_collection_authorization(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_consent_guard billium_collection_consent_gu_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_consent_guard
    ADD CONSTRAINT billium_collection_consent_gu_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, consent_ref, active_version) REFERENCES billing_public.billium_collection_consent_binding(tenant_id, installation_ref, seller_ref, environment, consent_ref, consent_version);


--
-- Name: billium_collection_dispatch_permit billium_collection_dispatch__tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit
    ADD CONSTRAINT billium_collection_dispatch__tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, authorization_ref) REFERENCES billing_public.billium_collection_authorization(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_dispatch_permit billium_collection_dispatch_p_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dispatch_permit
    ADD CONSTRAINT billium_collection_dispatch_p_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_dunning_case billium_collection_dunning_c_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_case
    ADD CONSTRAINT billium_collection_dunning_c_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, policy_id) REFERENCES billing_public.billium_collection_dunning_policy(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_dunning_case billium_collection_dunning_ca_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_dunning_case
    ADD CONSTRAINT billium_collection_dunning_ca_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, obligation_ref) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, obligation_ref);


--
-- Name: billium_collection_guard_tombstone billium_collection_guard_tomb_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_guard_tombstone
    ADD CONSTRAINT billium_collection_guard_tomb_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, consent_ref) REFERENCES billing_public.billium_collection_consent_guard(tenant_id, installation_ref, seller_ref, environment, consent_ref);


--
-- Name: billium_collection_refund_route billium_collection_refund_ro_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_refund_route
    ADD CONSTRAINT billium_collection_refund_ro_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, authorization_ref) REFERENCES billing_public.billium_collection_authorization(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_refund_route billium_collection_refund_rou_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_refund_route
    ADD CONSTRAINT billium_collection_refund_rou_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, reservation_ref) REFERENCES billing_public.billium_execution_reservation(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_collection_step billium_collection_step_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_collection_step
    ADD CONSTRAINT billium_collection_step_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, case_id) REFERENCES billing_public.billium_collection_dunning_case(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_customer_credit billium_customer_credit_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_customer_credit
    ADD CONSTRAINT billium_customer_credit_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_delivery_history billium_document_delivery_his_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery_history
    ADD CONSTRAINT billium_document_delivery_his_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, attempt_id) REFERENCES billing_public.billium_document_delivery(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_delivery billium_document_delivery_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_delivery
    ADD CONSTRAINT billium_document_delivery_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, request_id) REFERENCES billing_public.billium_document_render_blob(tenant_id, installation_ref, seller_ref, environment, request_id);


--
-- Name: billium_document_finalization billium_document_finalization_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_finalization
    ADD CONSTRAINT billium_document_finalization_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, profile_ref, profile_version) REFERENCES billing_public.billium_document_profile(tenant_id, installation_ref, seller_ref, environment, profile_ref, version);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller__fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller__fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, finalization_id, approved_snapshot_digest) REFERENCES billing_public.billium_document_finalization(tenant_id, installation_ref, seller_ref, environment, id, approved_snapshot_digest);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller__fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller__fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_legal billium_document_legal_tenant_id_installation_ref_seller_r_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_legal
    ADD CONSTRAINT billium_document_legal_tenant_id_installation_ref_seller_r_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, original_legal_document_ref) REFERENCES billing_public.billium_document_legal(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_number_journal billium_document_number_jour_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_number_journal
    ADD CONSTRAINT billium_document_number_jour_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, document_id) REFERENCES billing_public.billium_document_legal(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_number_journal billium_document_number_journ_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_number_journal
    ADD CONSTRAINT billium_document_number_journ_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, series_ref, period_key) REFERENCES billing_public.billium_document_series(tenant_id, installation_ref, seller_ref, environment, series_ref, period_key);


--
-- Name: billium_document_render_blob billium_document_render_blob_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_blob
    ADD CONSTRAINT billium_document_render_blob_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, request_id) REFERENCES billing_public.billium_document_render_request(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_render_diagnostic billium_document_render_diagn_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_diagnostic
    ADD CONSTRAINT billium_document_render_diagn_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, request_id) REFERENCES billing_public.billium_document_render_request(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_render_request billium_document_render_reque_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_render_request
    ADD CONSTRAINT billium_document_render_reque_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, document_id) REFERENCES billing_public.billium_document_legal(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_replacement billium_document_replacement_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_replacement
    ADD CONSTRAINT billium_document_replacement_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, replacement_id) REFERENCES billing_public.billium_document_legal(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_replacement billium_document_replacement_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_replacement
    ADD CONSTRAINT billium_document_replacement_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, original_id) REFERENCES billing_public.billium_document_legal(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_document_storage billium_document_storage_tenant_id_installation_ref_seller_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_document_storage
    ADD CONSTRAINT billium_document_storage_tenant_id_installation_ref_seller_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, request_id) REFERENCES billing_public.billium_document_render_request(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_execution_attempt billium_execution_attempt_id_last_replay_ref_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_id_last_replay_ref_fkey FOREIGN KEY (id, last_replay_ref) REFERENCES billing_public.billium_execution_original_replay(attempt_ref, id);


--
-- Name: billium_execution_attempt billium_execution_attempt_id_last_review_ref_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_id_last_review_ref_fkey FOREIGN KEY (id, last_review_ref) REFERENCES billing_public.billium_execution_recon_page(attempt_ref, id);


--
-- Name: billium_execution_attempt billium_execution_attempt_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_attempt
    ADD CONSTRAINT billium_execution_attempt_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, reservation_ref) REFERENCES billing_public.billium_execution_reservation(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_callback_material billium_execution_callback_ma_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_material
    ADD CONSTRAINT billium_execution_callback_ma_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, evidence_ref) REFERENCES billing_public.billium_execution_provider_evidence(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_callback_quarantine billium_execution_callback_qu_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_callback_quarantine
    ADD CONSTRAINT billium_execution_callback_qu_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, evidence_ref) REFERENCES billing_public.billium_execution_provider_evidence(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_capacity billium_execution_capacity_tenant_id_installation_ref_sell_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_capacity
    ADD CONSTRAINT billium_execution_capacity_tenant_id_installation_ref_sell_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref) REFERENCES billing_public.billium_execution_merchant_revision(tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref);


--
-- Name: billium_execution_cash_effect billium_execution_cash_effec_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_cash_effect
    ADD CONSTRAINT billium_execution_cash_effec_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, evidence_ref) REFERENCES billing_public.billium_execution_provider_evidence(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_cash_effect billium_execution_cash_effect_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_cash_effect
    ADD CONSTRAINT billium_execution_cash_effect_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_invoice_binding billium_execution_invoice_bi_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_invoice_binding
    ADD CONSTRAINT billium_execution_invoice_bi_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, invoice_id) REFERENCES billing_public.billium_invoice(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_execution_invoice_binding billium_execution_invoice_bin_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_invoice_binding
    ADD CONSTRAINT billium_execution_invoice_bin_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, reservation_ref) REFERENCES billing_public.billium_execution_reservation(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_original_replay billium_execution_original_re_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_re_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_original_replay billium_execution_original_replay_attempt_ref_review_ref_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_original_replay
    ADD CONSTRAINT billium_execution_original_replay_attempt_ref_review_ref_fkey FOREIGN KEY (attempt_ref, review_ref) REFERENCES billing_public.billium_execution_recon_page(attempt_ref, id);


--
-- Name: billium_execution_provider_evidence billium_execution_provider_ev_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_provider_evidence
    ADD CONSTRAINT billium_execution_provider_ev_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref) REFERENCES billing_public.billium_execution_merchant_revision(tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref);


--
-- Name: billium_execution_recon_page billium_execution_recon_page_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_recon_page
    ADD CONSTRAINT billium_execution_recon_page_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_execution_reservation billium_execution_reservation_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_execution_reservation
    ADD CONSTRAINT billium_execution_reservation_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref) REFERENCES billing_public.billium_execution_merchant_revision(tenant_id, installation_ref, seller_ref, environment, namespace, revision_ref);


--
-- Name: billium_feed_bootstrap_lease billium_feed_bootstrap_lease_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_feed_bootstrap_lease
    ADD CONSTRAINT billium_feed_bootstrap_lease_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, subscription_id) REFERENCES billing_public.billium_feed_subscription(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_fiscal_evidence billium_fiscal_evidence_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_evidence
    ADD CONSTRAINT billium_fiscal_evidence_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, intent_ref) REFERENCES billing_public.billium_fiscal_intent(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_fiscal_intent billium_fiscal_intent_tenant_id_installation_ref_seller_re_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_intent
    ADD CONSTRAINT billium_fiscal_intent_tenant_id_installation_ref_seller_re_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_fiscal_projection billium_fiscal_projection_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_fiscal_projection
    ADD CONSTRAINT billium_fiscal_projection_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, namespace, attempt_ref) REFERENCES billing_public.billium_execution_attempt(tenant_id, installation_ref, seller_ref, environment, namespace, id);


--
-- Name: billium_history_archive billium_history_archive_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_history_archive
    ADD CONSTRAINT billium_history_archive_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_history_row billium_history_row_tenant_id_installation_ref_seller_ref__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_history_row
    ADD CONSTRAINT billium_history_row_tenant_id_installation_ref_seller_ref__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_history_archive(tenant_id, installation_ref, seller_ref, environment, receipt_id);


--
-- Name: billium_idempotency_receipt billium_idempotency_receipt_tenant_id_installation_ref_ses_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_idempotency_receipt
    ADD CONSTRAINT billium_idempotency_receipt_tenant_id_installation_ref_ses_fkey FOREIGN KEY (tenant_id, installation_ref, session_epoch) REFERENCES billing_public.billium_financial_session(tenant_id, installation_ref, epoch);


--
-- Name: billium_inbox_conflict billium_inbox_conflict_tenant_id_installation_ref_seller_r_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_conflict
    ADD CONSTRAINT billium_inbox_conflict_tenant_id_installation_ref_seller_r_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, inbox_id, observation_scope) REFERENCES billing_public.billium_inbox_message(tenant_id, installation_ref, seller_ref, environment, id, observation_scope);


--
-- Name: billium_inbox_message billium_inbox_message_tenant_id_installation_ref_seller_re_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_inbox_message
    ADD CONSTRAINT billium_inbox_message_tenant_id_installation_ref_seller_re_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, partition_id, observation_scope) REFERENCES billing_public.billium_feed_partition(tenant_id, installation_ref, seller_ref, environment, id, observation_scope);


--
-- Name: billium_intent_binding billium_intent_binding_tenant_id_route_id_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_intent_binding
    ADD CONSTRAINT billium_intent_binding_tenant_id_route_id_fkey FOREIGN KEY (tenant_id, route_id) REFERENCES billing_public.billium_authority_route(tenant_id, id);


--
-- Name: billium_invoice_issue_source billium_invoice_issue_source_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_issue_source
    ADD CONSTRAINT billium_invoice_issue_source_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_invoice_line billium_invoice_line_tenant_id_installation_ref_seller_re_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_line
    ADD CONSTRAINT billium_invoice_line_tenant_id_installation_ref_seller_re_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, obligation_id) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_invoice_line billium_invoice_line_tenant_id_installation_ref_seller_ref_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_invoice_line
    ADD CONSTRAINT billium_invoice_line_tenant_id_installation_ref_seller_ref_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, invoice_id) REFERENCES billing_public.billium_invoice(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_ledger_origin billium_ledger_origin_tenant_id_installation_ref_seller_re_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_ledger_origin
    ADD CONSTRAINT billium_ledger_origin_tenant_id_installation_ref_seller_re_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_money_commit_log billium_money_commit_log_tenant_id_installation_ref_seller_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_money_commit_log
    ADD CONSTRAINT billium_money_commit_log_tenant_id_installation_ref_seller_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_observed_payment billium_observed_payment_id_applied_revision_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_observed_payment
    ADD CONSTRAINT billium_observed_payment_id_applied_revision_fkey FOREIGN KEY (id, applied_revision) REFERENCES billing_public.billium_payment_revision(payment_id, revision);


--
-- Name: billium_observed_payment billium_observed_payment_tenant_id_installation_ref_seller_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_observed_payment
    ADD CONSTRAINT billium_observed_payment_tenant_id_installation_ref_seller_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, parent_id) REFERENCES billing_public.billium_observed_payment(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_opaque_receipt_lookup billium_opaque_receipt_lookup_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_opaque_receipt_lookup
    ADD CONSTRAINT billium_opaque_receipt_lookup_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_outbox_command billium_outbox_command_tenant_id_installation_ref_seller_r_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_command
    ADD CONSTRAINT billium_outbox_command_tenant_id_installation_ref_seller_r_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_outbox_delivery billium_outbox_delivery_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_delivery
    ADD CONSTRAINT billium_outbox_delivery_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, event_id) REFERENCES billing_public.billium_outbox_event(tenant_id, installation_ref, seller_ref, environment, id) ON DELETE CASCADE;


--
-- Name: billium_outbox_delivery billium_outbox_delivery_tenant_id_installation_ref_seller_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_delivery
    ADD CONSTRAINT billium_outbox_delivery_tenant_id_installation_ref_seller_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, command_id) REFERENCES billing_public.billium_outbox_command(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_outbox_event billium_outbox_event_tenant_id_installation_ref_seller_ref_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_outbox_event
    ADD CONSTRAINT billium_outbox_event_tenant_id_installation_ref_seller_ref_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_payment_revision billium_payment_revision_tenant_id_installation_ref_selle_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_payment_revision
    ADD CONSTRAINT billium_payment_revision_tenant_id_installation_ref_selle_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_payment_revision billium_payment_revision_tenant_id_installation_ref_seller_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_payment_revision
    ADD CONSTRAINT billium_payment_revision_tenant_id_installation_ref_seller_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, payment_id) REFERENCES billing_public.billium_observed_payment(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_pending_payment_observation billium_pending_payment_observation_id_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_pending_payment_observation
    ADD CONSTRAINT billium_pending_payment_observation_id_fkey FOREIGN KEY (id) REFERENCES billing_public.billium_inbox_message(id);


--
-- Name: billium_rating_booked_charge billium_rating_booked_charge_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_booked_charge
    ADD CONSTRAINT billium_rating_booked_charge_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_rating_booked_charge billium_rating_booked_charge_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_booked_charge
    ADD CONSTRAINT billium_rating_booked_charge_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, quote_id) REFERENCES billing_public.billium_rating_quote(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_rating_price_version billium_rating_price_version_tenant_id_installation_ref_se_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_price_version
    ADD CONSTRAINT billium_rating_price_version_tenant_id_installation_ref_se_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_rating_run billium_rating_run_tenant_id_installation_ref_seller_ref_e_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_rating_run
    ADD CONSTRAINT billium_rating_run_tenant_id_installation_ref_seller_ref_e_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_receivable_correction billium_receivable_correctio_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correctio_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, invoice_id) REFERENCES billing_public.billium_invoice(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_receivable_correction billium_receivable_correctio_tenant_id_installation_ref_s_fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correctio_tenant_id_installation_ref_s_fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, obligation_id) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_receivable_correction billium_receivable_correctio_tenant_id_installation_ref_s_fkey3; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correctio_tenant_id_installation_ref_s_fkey3 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, issue_receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_receivable_correction billium_receivable_correction_issue_receipt_id_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correction_issue_receipt_id_fkey FOREIGN KEY (issue_receipt_id) REFERENCES billing_public.billium_invoice_issue_source(receipt_id);


--
-- Name: billium_receivable_correction billium_receivable_correction_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_receivable_correction
    ADD CONSTRAINT billium_receivable_correction_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_refund_comparison billium_refund_comparison_tenant_id_installation_ref_sell_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_comparison
    ADD CONSTRAINT billium_refund_comparison_tenant_id_installation_ref_sell_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, payment_id) REFERENCES billing_public.billium_observed_payment(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_refund_comparison billium_refund_comparison_tenant_id_installation_ref_sell_fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_comparison
    ADD CONSTRAINT billium_refund_comparison_tenant_id_installation_ref_sell_fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_refund_comparison billium_refund_comparison_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_comparison
    ADD CONSTRAINT billium_refund_comparison_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, resolved_by) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_refund_hold billium_refund_hold_tenant_id_installation_ref_seller_ref__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_refund_hold
    ADD CONSTRAINT billium_refund_hold_tenant_id_installation_ref_seller_ref__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, payment_id) REFERENCES billing_public.billium_observed_payment(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_occurrence_amendment billium_schedule_occurrence__tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence_amendment
    ADD CONSTRAINT billium_schedule_occurrence__tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_occurrence_amendment billium_schedule_occurrence_a_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence_amendment
    ADD CONSTRAINT billium_schedule_occurrence_a_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, occurrence_id) REFERENCES billing_public.billium_schedule_occurrence(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_se_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_se_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, rated_basis_ref) REFERENCES billing_public.billium_rating_run(tenant_id, installation_ref, seller_ref, environment, occurrence_ref, id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_se_fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_se_fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_occurrence billium_schedule_occurrence_tenant_id_installation_ref_sel_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_occurrence
    ADD CONSTRAINT billium_schedule_occurrence_tenant_id_installation_ref_sel_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, schedule_ref, revision_id) REFERENCES billing_public.billium_schedule_revision(tenant_id, installation_ref, seller_ref, environment, schedule_ref, id);


--
-- Name: billium_schedule_revision billium_schedule_revision_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_revision
    ADD CONSTRAINT billium_schedule_revision_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_corre_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_corre_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, snapshot_ref) REFERENCES billing_public.billium_usage_aggregate(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_corre_tenant_id_installation_ref_s_fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_corre_tenant_id_installation_ref_s_fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_schedule_usage_correction billium_schedule_usage_correc_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_schedule_usage_correction
    ADD CONSTRAINT billium_schedule_usage_correc_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, occurrence_ref, occurrence_id) REFERENCES billing_public.billium_schedule_occurrence(tenant_id, installation_ref, seller_ref, environment, occurrence_ref, id);


--
-- Name: billium_settlement_intent_closure billium_settlement_intent_cl_tenant_id_installation_ref_s_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent_closure
    ADD CONSTRAINT billium_settlement_intent_cl_tenant_id_installation_ref_s_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_settlement_intent_closure billium_settlement_intent_clo_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_intent_closure
    ADD CONSTRAINT billium_settlement_intent_clo_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, intent_id) REFERENCES billing_public.billium_settlement_intent(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_settlement_target billium_settlement_target_tenant_id_installation_ref_sell_fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_target
    ADD CONSTRAINT billium_settlement_target_tenant_id_installation_ref_sell_fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, obligation_id) REFERENCES billing_public.billium_obligation(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_settlement_target billium_settlement_target_tenant_id_installation_ref_selle_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_settlement_target
    ADD CONSTRAINT billium_settlement_target_tenant_id_installation_ref_selle_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, intent_id) REFERENCES billing_public.billium_settlement_intent(tenant_id, installation_ref, seller_ref, environment, billing_account_ref, currency, id);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller__fkey1; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller__fkey1 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, overage_occurrence_ref) REFERENCES billing_public.billium_schedule_occurrence(tenant_id, installation_ref, seller_ref, environment, occurrence_ref);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller__fkey2; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller__fkey2 FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_sponsored_slot billium_sponsored_slot_tenant_id_installation_ref_seller_r_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_sponsored_slot
    ADD CONSTRAINT billium_sponsored_slot_tenant_id_installation_ref_seller_r_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, base_occurrence_ref) REFERENCES billing_public.billium_schedule_occurrence(tenant_id, installation_ref, seller_ref, environment, occurrence_ref);


--
-- Name: billium_usage_aggregate billium_usage_aggregate_tenant_id_installation_ref_seller__fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_aggregate
    ADD CONSTRAINT billium_usage_aggregate_tenant_id_installation_ref_seller__fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_usage_fact billium_usage_fact_tenant_id_installation_ref_seller_ref_e_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_fact
    ADD CONSTRAINT billium_usage_fact_tenant_id_installation_ref_seller_ref_e_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, receipt_id) REFERENCES billing_public.billium_idempotency_receipt(tenant_id, installation_ref, seller_ref, environment, id);


--
-- Name: billium_usage_source_completeness billium_usage_source_complete_tenant_id_installation_ref_s_fkey; Type: FK CONSTRAINT; Schema: billing_public; Owner: -
--

ALTER TABLE ONLY billing_public.billium_usage_source_completeness
    ADD CONSTRAINT billium_usage_source_complete_tenant_id_installation_ref_s_fkey FOREIGN KEY (tenant_id, installation_ref, seller_ref, environment, source_ref) REFERENCES billing_public.billium_usage_source_head(tenant_id, installation_ref, seller_ref, environment, source_ref);


--
-- Name: billium_intent_binding axg_scope_binding; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_binding ON billing_public.billium_intent_binding TO billium_app USING ((EXISTS ( SELECT
   FROM billing_public.billium_authority_route
  WHERE (billium_authority_route.id = billium_intent_binding.route_id))));


--
-- Name: billium_authority_cutover axg_scope_cutover; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_cutover ON billing_public.billium_authority_cutover TO billium_app USING (((installation_ref = current_setting('billium.installation_ref'::text, true)) AND (seller_ref = current_setting('billium.seller_ref'::text, true)) AND (environment = current_setting('billium.environment'::text, true))));


--
-- Name: billium_financial_session axg_scope_installation; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_installation ON billing_public.billium_financial_session TO billium_app USING ((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_installation_state axg_scope_installation; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_installation ON billing_public.billium_installation_state TO billium_app USING ((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_module_state axg_scope_installation; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_installation ON billing_public.billium_module_state TO billium_app USING ((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_module_transitions axg_scope_installation; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_installation ON billing_public.billium_module_transitions TO billium_app USING ((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_authority_route axg_scope_routing; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_routing ON billing_public.billium_authority_route TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif")) AND (owner_namespace = ( SELECT NULLIF(current_setting('billium.intent_owner_namespace'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_ack axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_accounting_ack TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_ack_admission axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_accounting_ack_admission TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_ack_receipt axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_accounting_ack_receipt TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_ack_transition axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_accounting_ack_transition TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_fact axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_accounting_fact TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_allocation axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_allocation TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_balance_checkpoint axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_balance_checkpoint TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_authorization axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_authorization TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_charge axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_charge TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_consent_binding axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_consent_binding TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_consent_guard axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_consent_guard TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_dispatch_permit axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_dispatch_permit TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_dunning_case axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_dunning_case TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_dunning_policy axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_dunning_policy TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_guard_tombstone axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_guard_tombstone TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_recurring_owner axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_recurring_owner TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_refund_route axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_refund_route TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_collection_step axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_collection_step TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_customer_credit axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_customer_credit TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_delivery axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_delivery TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_delivery_history axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_delivery_history TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_finalization axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_finalization TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_legal axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_legal TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_number_journal axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_number_journal TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_profile axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_profile TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_render_blob axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_render_blob TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_render_diagnostic axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_render_diagnostic TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_render_request axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_render_request TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_replacement axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_replacement TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_series axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_series TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_document_storage axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_document_storage TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_attempt axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_attempt TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_callback_material axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_callback_material TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_callback_quarantine axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_callback_quarantine TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_capacity axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_capacity TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_cash_effect axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_cash_effect TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_hold_resolution axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_hold_resolution TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_invoice_binding axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_invoice_binding TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_merchant_revision axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_merchant_revision TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_original_replay axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_original_replay TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_provider_evidence axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_provider_evidence TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_recon_page axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_recon_page TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_execution_reservation axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_execution_reservation TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_feed_bootstrap_lease axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_feed_bootstrap_lease TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_feed_command_lease axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_feed_command_lease TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_feed_partition axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_feed_partition TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif")) AND (observation_scope = ( SELECT NULLIF(current_setting('billium.observation_scope'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_feed_subscription axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_feed_subscription TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_fiscal_evidence axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_fiscal_evidence TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_fiscal_intent axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_fiscal_intent TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_fiscal_policy axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_fiscal_policy TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_fiscal_projection axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_fiscal_projection TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_history_archive axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_history_archive TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_history_row axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_history_row TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_http_nonce axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_http_nonce TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_idempotency_receipt axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_idempotency_receipt TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_inbox_conflict axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_inbox_conflict TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif")) AND (observation_scope = ( SELECT NULLIF(current_setting('billium.observation_scope'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_inbox_message axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_inbox_message TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif")) AND (observation_scope = ( SELECT NULLIF(current_setting('billium.observation_scope'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_invoice axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_invoice TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_invoice_issue_source axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_invoice_issue_source TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_invoice_line axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_invoice_line TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_ledger_origin axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_ledger_origin TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_money_commit_log axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_money_commit_log TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_obligation axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_obligation TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_observed_payment axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_observed_payment TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_opaque_receipt_lookup axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_opaque_receipt_lookup TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_outbox_command axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_outbox_command TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_outbox_delivery axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_outbox_delivery TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_outbox_event axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_outbox_event TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_outbox_watermark axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_outbox_watermark TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_payment_revision axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_payment_revision TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_pending_payment_observation axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_pending_payment_observation TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_rating_booked_charge axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_rating_booked_charge TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_rating_price_version axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_rating_price_version TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_rating_quote axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_rating_quote TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_rating_run axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_rating_run TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_rating_tax_policy axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_rating_tax_policy TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_receivable_correction axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_receivable_correction TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_refund_comparison axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_refund_comparison TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_refund_hold axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_refund_hold TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_schedule_occurrence axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_schedule_occurrence TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_schedule_occurrence_amendment axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_schedule_occurrence_amendment TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_schedule_revision axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_schedule_revision TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_schedule_usage_correction axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_schedule_usage_correction TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_settlement_intent axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_settlement_intent TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_settlement_intent_closure axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_settlement_intent_closure TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_settlement_target axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_settlement_target TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_sponsored_slot axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_sponsored_slot TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_aggregate axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_aggregate TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_fact axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_fact TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_source_completeness axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_source_completeness TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_source_finality_contract axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_source_finality_contract TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_source_head axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_source_head TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_usage_stream axg_scope_seller; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_scope_seller ON billing_public.billium_usage_stream TO billium_app USING (((installation_ref = ( SELECT NULLIF(current_setting('billium.installation_ref'::text, true), ''::text) AS "nullif")) AND (seller_ref = ( SELECT NULLIF(current_setting('billium.seller_ref'::text, true), ''::text) AS "nullif")) AND (environment = ( SELECT NULLIF(current_setting('billium.environment'::text, true), ''::text) AS "nullif"))));


--
-- Name: billium_accounting_ack axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_accounting_ack AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_accounting_ack_admission axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_accounting_ack_admission AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_accounting_ack_receipt axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_accounting_ack_receipt AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_accounting_ack_transition axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_accounting_ack_transition AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_accounting_fact axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_accounting_fact AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_allocation axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_allocation AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_authority_cutover axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_authority_cutover AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = current_setting('billium.tenant_id'::text, true)));


--
-- Name: billium_authority_route axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_authority_route AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_balance_checkpoint axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_balance_checkpoint AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_authorization axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_authorization AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_charge axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_charge AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_consent_binding axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_consent_binding AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_consent_guard axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_consent_guard AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_dispatch_permit axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_dispatch_permit AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_dunning_case axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_dunning_case AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_dunning_policy axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_dunning_policy AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_guard_tombstone axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_guard_tombstone AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_recurring_owner axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_recurring_owner AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_refund_route axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_refund_route AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_collection_step axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_collection_step AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_customer_credit axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_customer_credit AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_delivery axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_delivery AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_delivery_history axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_delivery_history AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_finalization axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_finalization AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_legal axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_legal AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_number_journal axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_number_journal AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_profile axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_profile AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_render_blob axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_render_blob AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_render_diagnostic axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_render_diagnostic AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_render_request axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_render_request AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_replacement axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_replacement AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_series axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_series AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_document_storage axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_document_storage AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_attempt axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_attempt AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_callback_material axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_callback_material AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_callback_quarantine axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_callback_quarantine AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_capacity axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_capacity AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_cash_effect axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_cash_effect AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_hold_resolution axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_hold_resolution AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_invoice_binding axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_invoice_binding AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_merchant_revision axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_merchant_revision AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_original_replay axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_original_replay AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_provider_evidence axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_provider_evidence AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_recon_page axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_recon_page AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_execution_reservation axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_execution_reservation AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_feed_bootstrap_lease axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_feed_bootstrap_lease AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_feed_command_lease axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_feed_command_lease AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_feed_partition axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_feed_partition AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_feed_subscription axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_feed_subscription AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_financial_session axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_financial_session AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_fiscal_evidence axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_fiscal_evidence AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_fiscal_intent axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_fiscal_intent AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_fiscal_policy axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_fiscal_policy AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_fiscal_projection axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_fiscal_projection AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_history_archive axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_history_archive AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_history_row axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_history_row AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_http_nonce axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_http_nonce AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_idempotency_receipt axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_idempotency_receipt AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_inbox_conflict axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_inbox_conflict AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_inbox_message axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_inbox_message AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_installation_state axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_installation_state AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_intent_binding axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_intent_binding AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_invoice axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_invoice AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_invoice_issue_source axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_invoice_issue_source AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_invoice_line axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_invoice_line AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_ledger_origin axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_ledger_origin AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_module_state axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_module_state AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_module_transitions axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_module_transitions AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_money_commit_log axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_money_commit_log AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_obligation axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_obligation AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_observed_payment axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_observed_payment AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_opaque_receipt_lookup axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_opaque_receipt_lookup AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_outbox_command axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_outbox_command AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_outbox_delivery axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_outbox_delivery AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_outbox_event axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_outbox_event AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_outbox_watermark axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_outbox_watermark AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_payment_revision axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_payment_revision AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_pending_payment_observation axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_pending_payment_observation AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_rating_booked_charge axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_rating_booked_charge AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_rating_price_version axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_rating_price_version AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_rating_quote axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_rating_quote AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_rating_run axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_rating_run AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_rating_tax_policy axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_rating_tax_policy AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_receivable_correction axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_receivable_correction AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_refund_comparison axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_refund_comparison AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_refund_hold axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_refund_hold AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_schedule_occurrence axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_schedule_occurrence AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_schedule_occurrence_amendment axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_schedule_occurrence_amendment AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_schedule_revision axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_schedule_revision AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_schedule_usage_correction axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_schedule_usage_correction AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_settlement_intent axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_settlement_intent AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_settlement_intent_closure axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_settlement_intent_closure AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_settlement_target axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_settlement_target AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_sponsored_slot axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_sponsored_slot AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_aggregate axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_aggregate AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_fact axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_fact AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_source_completeness axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_source_completeness AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_source_finality_contract axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_source_finality_contract AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_source_head axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_source_head AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_usage_stream axg_tenant; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY axg_tenant ON billing_public.billium_usage_stream AS RESTRICTIVE TO billium_app USING (((tenant_id)::text = ( SELECT NULLIF(current_setting('billium.tenant_id'::text, true), ''::text) AS "nullif")));


--
-- Name: billium_accounting_ack; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_accounting_ack ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_accounting_ack_admission; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_accounting_ack_admission ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_accounting_ack_receipt; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_accounting_ack_receipt ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_accounting_ack_transition; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_accounting_ack_transition ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_accounting_fact; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_accounting_fact ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_allocation; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_allocation ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_authority_cutover; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_authority_cutover ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_authority_route; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_authority_route ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_balance_checkpoint; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_balance_checkpoint ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_authorization; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_authorization ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_charge; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_charge ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_consent_binding; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_consent_binding ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_consent_guard; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_consent_guard ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_dispatch_permit; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_dispatch_permit ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_dunning_case; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_dunning_case ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_dunning_policy; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_dunning_policy ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_guard_tombstone; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_guard_tombstone ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_recurring_owner; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_recurring_owner ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_refund_route; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_refund_route ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_collection_step; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_collection_step ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_customer_credit; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_customer_credit ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_delivery; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_delivery ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_delivery_history; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_delivery_history ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_finalization; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_finalization ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_legal; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_legal ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_number_journal; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_number_journal ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_profile; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_profile ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_render_blob; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_render_blob ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_render_diagnostic; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_render_diagnostic ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_render_request; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_render_request ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_replacement; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_replacement ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_series; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_series ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_document_storage; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_document_storage ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_attempt; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_attempt ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_callback_material; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_callback_material ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_callback_quarantine; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_callback_quarantine ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_capacity; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_capacity ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_cash_effect; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_cash_effect ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_hold_resolution; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_hold_resolution ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_invoice_binding; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_invoice_binding ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_merchant_revision; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_merchant_revision ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_original_replay; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_original_replay ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_provider_evidence; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_provider_evidence ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_recon_page; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_recon_page ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_execution_reservation; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_execution_reservation ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_feed_bootstrap_lease; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_feed_bootstrap_lease ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_feed_command_lease; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_feed_command_lease ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_feed_partition; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_feed_partition ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_feed_subscription; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_feed_subscription ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_financial_session; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_financial_session ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_fiscal_evidence; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_fiscal_evidence ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_fiscal_intent; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_fiscal_intent ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_fiscal_policy; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_fiscal_policy ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_fiscal_projection; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_fiscal_projection ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_history_archive; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_history_archive ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_history_row; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_history_row ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_http_nonce; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_http_nonce ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_idempotency_receipt; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_idempotency_receipt ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_inbox_conflict; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_inbox_conflict ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_inbox_message; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_inbox_message ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_installation_state; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_installation_state ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_intent_binding; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_intent_binding ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_invoice; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_invoice ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_invoice_issue_source; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_invoice_issue_source ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_invoice_line; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_invoice_line ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_ledger_origin; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_ledger_origin ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_module_state; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_module_state ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_module_transitions; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_module_transitions ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_money_commit_log; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_money_commit_log ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_obligation; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_obligation ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_observed_payment; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_observed_payment ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_opaque_receipt_lookup; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_opaque_receipt_lookup ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_outbox_command; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_outbox_command ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_outbox_delivery; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_outbox_delivery ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_outbox_event; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_outbox_event ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_outbox_watermark; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_outbox_watermark ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_payment_revision; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_payment_revision ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_pending_payment_observation; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_pending_payment_observation ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_rating_booked_charge; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_rating_booked_charge ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_rating_price_version; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_rating_price_version ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_rating_quote; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_rating_quote ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_rating_run; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_rating_run ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_rating_tax_policy; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_rating_tax_policy ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_receivable_correction; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_receivable_correction ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_refund_comparison; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_refund_comparison ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_refund_hold; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_refund_hold ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_schedule_occurrence; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_schedule_occurrence ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_schedule_occurrence_amendment; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_schedule_occurrence_amendment ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_schedule_revision; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_schedule_revision ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_schedule_usage_correction; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_schedule_usage_correction ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_settlement_intent; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_settlement_intent ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_settlement_intent_closure; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_settlement_intent_closure ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_settlement_target; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_settlement_target ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_sponsored_slot; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_sponsored_slot ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_aggregate; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_aggregate ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_fact; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_fact ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_source_completeness; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_source_completeness ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_source_finality_contract; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_source_finality_contract ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_source_head; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_source_head ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_usage_stream; Type: ROW SECURITY; Schema: billing_public; Owner: -
--

ALTER TABLE billing_public.billium_usage_stream ENABLE ROW LEVEL SECURITY;

--
-- Name: billium_authority_cutover cutover_control; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY cutover_control ON billing_public.billium_authority_cutover USING (((CURRENT_USER = 'billium_cutover'::name) AND ((tenant_id)::text = current_setting('billium.tenant_id'::text, true)) AND (installation_ref = current_setting('billium.installation_ref'::text, true)) AND (seller_ref = current_setting('billium.seller_ref'::text, true)) AND (environment = current_setting('billium.environment'::text, true))));


--
-- Name: billium_http_nonce expired_only; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY expired_only ON billing_public.billium_http_nonce AS RESTRICTIVE FOR DELETE TO billium_app USING ((expires_at <= statement_timestamp()));


--
-- Name: billium_money_commit_log journal_trigger_insert; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY journal_trigger_insert ON billing_public.billium_money_commit_log FOR INSERT TO billium_owner WITH CHECK ((((tenant_id)::text = current_setting('billium.tenant_id'::text)) AND (installation_ref = current_setting('billium.installation_ref'::text)) AND (seller_ref = current_setting('billium.seller_ref'::text)) AND (environment = current_setting('billium.environment'::text))));


--
-- Name: billium_opaque_receipt_lookup match_original; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY match_original ON billing_public.billium_opaque_receipt_lookup AS RESTRICTIVE FOR INSERT TO billium_app WITH CHECK ((EXISTS ( SELECT
   FROM billing_public.billium_opaque_receipt_source r
  WHERE ((r.receipt_id = billium_opaque_receipt_lookup.receipt_id) AND (r.receipt_class = billium_opaque_receipt_lookup.receipt_class) AND (r.receipt_ref = billium_opaque_receipt_lookup.receipt_ref)))));


--
-- Name: billium_financial_session session_control; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY session_control ON billing_public.billium_financial_session TO billium_owner USING ((((tenant_id)::text = current_setting('billium.tenant_id'::text, true)) AND (installation_ref = current_setting('billium.installation_ref'::text, true))));


--
-- Name: billium_financial_session session_cutover; Type: POLICY; Schema: billing_public; Owner: -
--

CREATE POLICY session_cutover ON billing_public.billium_financial_session USING (((CURRENT_USER = 'billium_cutover'::name) AND ((tenant_id)::text = current_setting('billium.tenant_id'::text, true)) AND (installation_ref = current_setting('billium.installation_ref'::text, true))));


--
-- PostgreSQL database dump complete
--

\unrestrict 2GePvhMhenYxKGH6YDAs32sfu2Deg9yMaP9LljSobOwHldpg9xexdwHXWnrakQ8

