<?php

declare(strict_types=1);

use Billium\Core\Database\BilliumSchema;
use Billium\Platform\Internal\Installation\Rows;
use Packman\Schema\Laravel\PackmanMigration;

return new class extends PackmanMigration
{
    public $withinTransaction = false;

    public function up(): void
    {
        $db = $this->db();
        $receiptTable = BilliumSchema::qualify('billium_idempotency_receipt');
        $through = $db->scalar("SELECT max(id) FROM {$receiptTable}", [], false);
        if ($through === null) {
            return;
        }
        if ($db->transactionLevel() !== 0 || $db->getPdo()->inTransaction()) {
            throw new LogicException('Run the platform receipt lookup migrations outside Packman --modules before upgrading a database with receipts.');
        }

        $through = Rows::int($through);
        $after = null;
        // The committed trigger handles every receipt completed after the expansion, including old in-progress claims.
        while ($after !== $through) {
            $lowerBound = $after === null ? '' : 'AND id > ?';
            $sql = BilliumSchema::sql(<<<SQL
                WITH batch AS MATERIALIZED (
                    SELECT id, financial_scope, seller_ref, environment, outcome, result
                    FROM __SCHEMA__.billium_idempotency_receipt
                    WHERE id <= ? {$lowerBound}
                    ORDER BY id
                    LIMIT 1000
                ), indexed AS (
                    INSERT INTO __SCHEMA__.billium_opaque_receipt_lookup
                        (receipt_id, installation_ref, seller_ref, environment, receipt_class, receipt_ref)
                    SELECT id, financial_scope->>'installationRef', seller_ref, environment, result->>'class', result#>>'{body,receiptRef}'
                    FROM batch
                    WHERE outcome = 'accepted' AND (financial_scope->>'installationRef') IS NOT NULL
                      AND octet_length(result->>'class') BETWEEN 1 AND 200
                      AND octet_length(result#>>'{body,receiptRef}') BETWEEN 1 AND 200
                    ON CONFLICT (receipt_id) DO NOTHING
                )
                SELECT max(id) FROM batch
                SQL);
            $bindings = $after === null ? [$through] : [$through, $after];
            $after = $db->transaction(static function () use ($db, $sql, $bindings): ?int {
                $db->statement("SET LOCAL lock_timeout = '2s'");
                $db->statement("SET LOCAL statement_timeout = '30s'");

                $lastId = $db->scalar($sql, $bindings, false);

                return $lastId === null ? null : Rows::int($lastId);
            });
            if ($after === null) {
                break;
            }
        }

    }

    public function down(): never
    {
        throw new LogicException('Billium migrations are forward-only.');
    }
};
