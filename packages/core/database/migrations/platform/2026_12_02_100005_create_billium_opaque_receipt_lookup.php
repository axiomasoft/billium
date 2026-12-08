<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema;
use Billium\Core\Internal\Database\BilliumRls;
use Billium\Platform\Internal\Installation\RuntimeGrants;
use Illuminate\Support\Facades\DB;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public function up(): void
    {
        $db = DB::connection($this->getConnection());
        $db->unprepared(BilliumSchema::sql(<<<'SQL'
            SET LOCAL lock_timeout = '2s';
            SET LOCAL statement_timeout = '60s';

            CREATE OR REPLACE FUNCTION __SCHEMA__.billium_append_money_commit(p_kind text, p_epoch bigint)
            RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
            DECLARE
                commit_number bigint;
            BEGIN
                IF NOT EXISTS (
                    SELECT 1 FROM __SCHEMA__.billium_financial_session
                    WHERE installation_ref = NULLIF(pg_catalog.current_setting('billium.installation_ref', true), '')
                      AND epoch = p_epoch AND state IN ('active', 'recovery')
                ) THEN
                    RAISE EXCEPTION 'billium: money commit requires an admitted session' USING ERRCODE = '42501';
                END IF;
                INSERT INTO __SCHEMA__.billium_money_commit_log(kind, session_epoch)
                VALUES (p_kind, p_epoch) RETURNING commit_no INTO commit_number;
                RETURN commit_number;
            END $$;
            REVOKE ALL ON FUNCTION __SCHEMA__.billium_append_money_commit(text, bigint) FROM PUBLIC;

            CREATE OR REPLACE FUNCTION __SCHEMA__.billium_record_module_schema_upgrade(p_module text, p_from integer, p_to integer)
            RETURNS void LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
                WITH upgraded AS (
                    UPDATE __SCHEMA__.billium_module_state
                    SET schema_version = p_to, generation = generation + 1, updated_at = clock_timestamp(),
                        last_transition_ref = 'schema:' || encode(sha256(convert_to(
                            jsonb_build_array(installation_ref, module_id, p_from, p_to, generation)::text, 'UTF8'
                        )), 'hex')
                    WHERE module_id = p_module AND schema_version = p_from AND p_to > p_from
                    RETURNING installation_ref, module_id, state, generation, last_transition_ref
                )
                INSERT INTO __SCHEMA__.billium_module_transitions
                    (transition_ref, installation_ref, module_id, from_state, to_state, from_generation,
                     to_generation, actor_ref, reason)
                SELECT last_transition_ref, installation_ref, module_id, state, state, generation - 1,
                    generation, 'billium:schema-migration', 'Installed schema upgraded from ' || p_from || ' to ' || p_to
                FROM upgraded;
            $$;
            REVOKE ALL ON FUNCTION __SCHEMA__.billium_record_module_schema_upgrade(text, integer, integer) FROM PUBLIC;

            CREATE TABLE __SCHEMA__.billium_opaque_receipt_lookup (
                receipt_id bigint PRIMARY KEY REFERENCES __SCHEMA__.billium_idempotency_receipt(id) ON DELETE RESTRICT,
                installation_ref text NOT NULL,
                seller_ref text NOT NULL,
                environment text NOT NULL,
                receipt_class text NOT NULL,
                receipt_ref text NOT NULL
            );

            CREATE INDEX billium_opaque_receipt_lookup_key
                ON __SCHEMA__.billium_opaque_receipt_lookup (installation_ref, seller_ref, environment, receipt_class, receipt_ref);

            CREATE FUNCTION __SCHEMA__.billium_index_opaque_receipt() RETURNS trigger
            LANGUAGE plpgsql SECURITY DEFINER
            SET search_path = pg_catalog, pg_temp AS $$
            BEGIN
                INSERT INTO __SCHEMA__.billium_opaque_receipt_lookup
                    (receipt_id, installation_ref, seller_ref, environment, receipt_class, receipt_ref)
                SELECT NEW.id, NEW.financial_scope->>'installationRef', NEW.seller_ref, NEW.environment, NEW.result->>'class', NEW.result#>>'{body,receiptRef}'
                WHERE NEW.outcome = 'accepted' AND (NEW.financial_scope->>'installationRef') IS NOT NULL
                  AND octet_length(NEW.result->>'class') BETWEEN 1 AND 200
                  AND octet_length(NEW.result#>>'{body,receiptRef}') BETWEEN 1 AND 200;
                RETURN NEW;
            END $$;
            REVOKE ALL ON FUNCTION __SCHEMA__.billium_index_opaque_receipt() FROM PUBLIC;

            -- The trigger's lock on the source serializes the backfill with concurrent receipt writes.
            CREATE TRIGGER billium_index_opaque_receipt
                AFTER INSERT OR UPDATE OF outcome ON __SCHEMA__.billium_idempotency_receipt
                FOR EACH ROW EXECUTE FUNCTION __SCHEMA__.billium_index_opaque_receipt();

            INSERT INTO __SCHEMA__.billium_opaque_receipt_lookup
                (receipt_id, installation_ref, seller_ref, environment, receipt_class, receipt_ref)
            SELECT id, financial_scope->>'installationRef', seller_ref, environment, result->>'class', result#>>'{body,receiptRef}'
            FROM __SCHEMA__.billium_idempotency_receipt
            WHERE outcome = 'accepted' AND (financial_scope->>'installationRef') IS NOT NULL
              AND octet_length(result->>'class') BETWEEN 1 AND 200
              AND octet_length(result#>>'{body,receiptRef}') BETWEEN 1 AND 200;

            SELECT __SCHEMA__.billium_record_module_schema_upgrade('platform', 4, 5);
            SQL));
        RuntimeGrants::revokeAll('billium_money_commit_log');
        RuntimeGrants::grant('SELECT', 'billium_money_commit_log');
        RuntimeGrants::grant('EXECUTE', 'FUNCTION billium_append_money_commit(text,bigint)');
        RuntimeGrants::grant('SELECT', 'billium_opaque_receipt_lookup');
        BilliumRls::groupA($db, ['billium_opaque_receipt_lookup']);
    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
