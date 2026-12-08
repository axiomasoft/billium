<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema;
use Billium\Platform\Internal\Installation\RuntimeGrants;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public function up(): void
    {
        // Old workers retain their journal grant and module generation through the historical scan.
        $this->db()->statement("SET LOCAL lock_timeout = '2s'");
        $this->db()->statement("SET LOCAL statement_timeout = '30s'");
        RuntimeGrants::revokeAll('billium_money_commit_log');
        RuntimeGrants::grant('SELECT', 'billium_money_commit_log');
        $this->db()->unprepared(BilliumSchema::sql(<<<'SQL'
            SELECT __SCHEMA__.billium_record_module_schema_upgrade('platform', 4, 7);
            SELECT __SCHEMA__.billium_record_module_schema_upgrade('platform', 5, 7);
            SQL));
    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
