<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema as OwnerSchema;
use Billium\Core\Internal\Database\BilliumRls;
use Billium\Platform\Internal\Installation\BilliumSchema;
use Billium\Platform\Internal\Installation\RuntimeGrants;
use Illuminate\Support\Facades\DB;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public function up(): void
    {
        foreach (['billium_document_finalization', 'billium_document_series', 'billium_document_legal'] as $name) {
            $table = BilliumSchema::qualify($name);
            DB::statement("ALTER TABLE {$table} DROP CONSTRAINT {$name}_document_type_check,
                ADD CHECK (document_type IN ('invoice', 'credit_note', 'correction', 'act', 'upd'))");
        }

        $legal = BilliumSchema::qualify('billium_document_legal');
        $delivery = BilliumSchema::qualify('billium_document_delivery');
        $guard = BilliumSchema::qualify('billium_closing_invoice_guard');
        DB::unprepared(OwnerSchema::sql(<<<SQL
            ALTER TABLE {$legal}
                ADD linked_invoice_ref text,
                ADD linked_invoice_document_id bigint REFERENCES {$legal}(id) ON DELETE RESTRICT,
                ADD UNIQUE (id, seller_ref, environment),
                ADD CHECK ((document_type IN ('act','upd')) = (linked_invoice_document_id IS NOT NULL)),
                ADD CHECK ((linked_invoice_document_id IS NULL) = (linked_invoice_ref IS NULL));

            CREATE FUNCTION {$guard}() RETURNS trigger LANGUAGE plpgsql
            SET search_path = pg_catalog, pg_temp AS $$
            DECLARE parent_id bigint;
            BEGIN
                IF TG_OP = 'UPDATE' THEN
                    IF (NEW.linked_invoice_ref, NEW.linked_invoice_document_id) IS DISTINCT FROM
                       (OLD.linked_invoice_ref, OLD.linked_invoice_document_id) THEN
                        RAISE EXCEPTION 'closing invoice link is immutable' USING ERRCODE = '23514';
                    END IF;
                ELSIF NEW.document_type IN ('act','upd') THEN
                    SELECT id INTO parent_id FROM {$legal}
                    WHERE seller_ref = NEW.seller_ref AND environment = NEW.environment
                      AND legal_document_ref = NEW.linked_invoice_ref AND document_type = 'invoice' AND status = 'issued'
                    FOR SHARE;
                    IF parent_id IS NULL OR (NEW.linked_invoice_document_id IS NOT NULL AND NEW.linked_invoice_document_id <> parent_id) THEN
                        RAISE EXCEPTION 'closing document requires an issued invoice in scope' USING ERRCODE = '23503';
                    END IF;
                    NEW.linked_invoice_document_id := parent_id;
                END IF;
                RETURN NEW;
            END $$;
            REVOKE ALL ON FUNCTION {$guard}() FROM PUBLIC;
            CREATE TRIGGER billium_closing_invoice_link BEFORE INSERT OR UPDATE OF linked_invoice_ref, linked_invoice_document_id
                ON {$legal} FOR EACH ROW EXECUTE FUNCTION {$guard}();

            CREATE TABLE __SCHEMA__.billium_document_delivery (
                id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                legal_document_id bigint NOT NULL,
                seller_ref text NOT NULL,
                environment text NOT NULL CHECK (environment IN ('test','live')),
                attempt_key text NOT NULL,
                channel text NOT NULL,
                status text NOT NULL CHECK (status IN ('queued','sent','delivered','signed','rejected','failed')),
                external_envelope_id text,
                signed_at timestamptz,
                rejection_reason text,
                version integer NOT NULL DEFAULT 1 CHECK (version >= 1),
                created_at timestamptz NOT NULL,
                updated_at timestamptz NOT NULL,
                UNIQUE (seller_ref, environment, legal_document_id, attempt_key),
                FOREIGN KEY (legal_document_id, seller_ref, environment)
                    REFERENCES {$legal}(id, seller_ref, environment) ON DELETE RESTRICT,
                CHECK ((status = 'signed') = (signed_at IS NOT NULL))
            );
            SQL));
        RuntimeGrants::grant('SELECT, INSERT, UPDATE (status, external_envelope_id, signed_at, rejection_reason, version, updated_at)', $delivery);
        BilliumRls::groupB(DB::connection($this->getConnection()), ['billium_document_delivery']);
    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
