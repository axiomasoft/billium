<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema;
use Illuminate\Support\Facades\DB;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public function up(): void
    {
        DB::unprepared(BilliumSchema::sql(<<<'SQL'
            SET LOCAL lock_timeout = '2s';
            SET LOCAL statement_timeout = '5min';
            ALTER TABLE __SCHEMA__.billium_document_finalization VALIDATE CONSTRAINT billium_document_finalization_document_type_check;
            ALTER TABLE __SCHEMA__.billium_document_series VALIDATE CONSTRAINT billium_document_series_document_type_check;
            ALTER TABLE __SCHEMA__.billium_document_legal
                VALIDATE CONSTRAINT billium_document_legal_document_type_check,
                VALIDATE CONSTRAINT billium_document_legal_invoice_fk,
                VALIDATE CONSTRAINT billium_document_legal_closing_type_check,
                VALIDATE CONSTRAINT billium_document_legal_invoice_link_check;
            SELECT __SCHEMA__.billium_record_module_schema_upgrade('documents', 4, 6);
            SQL));
    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
