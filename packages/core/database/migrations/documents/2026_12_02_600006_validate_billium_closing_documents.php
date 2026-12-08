<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema;
use Illuminate\Support\Facades\DB;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public function up(): void
    {
        // Packman holds the expansion locks to the end of --modules. Run the validation scans
        // afterwards with database/maintenance/validate-closing-documents.sql in a separate owner session.
        DB::unprepared(BilliumSchema::sql(<<<'SQL'
            SET LOCAL lock_timeout = '2s';
            SET LOCAL statement_timeout = '30s';
            SELECT __SCHEMA__.billium_record_module_schema_upgrade('documents', 4, 6);
            SQL));
    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
