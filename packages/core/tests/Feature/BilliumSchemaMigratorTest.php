<?php

declare(strict_types=1);

namespace Billium\Core\Tests\Feature;

use Billium\Core\Contracts\Modules\ModuleRegistry;
use Billium\Core\Data\Modules\MigrationIdentity;
use Billium\Core\Tests\DatabaseTestCase;
use Billium\Core\Tests\TestEnvironment;
use Illuminate\Database\QueryException;
use Illuminate\Support\Facades\DB;
use LogicException;
use Packman\Schema\Contracts\Migration\SchemaMigrator;
use Packman\Schema\Contracts\Migration\SchemaSets;
use Packman\Schema\Enums\SchemaLifecycle;
use Packman\Schema\Enums\SchemaScope;
use Packman\Schema\Laravel\PackmanMigration;
use Packman\Schema\Testing\MigratesSchemaSets;
use PHPUnit\Framework\Attributes\Group;

#[Group('pg')]
final class BilliumSchemaMigratorTest extends DatabaseTestCase
{
    use MigratesSchemaSets;

    protected function migratesFromEmptyDatabase(): bool
    {
        return true;
    }

    public function test_packman_schema_migrator_tracks_billium_platform_and_module_sets(): void
    {
        self::assertNotNull($this->app);
        $sets = $this->app->make(SchemaSets::class);
        $platformOnly = $sets->forScope(SchemaScope::Central, includeModules: false);
        self::assertSame(['axiomasoft/billium-core:billium-platform'], array_map(static fn ($set): string => $set->id(), $platformOnly));

        $statuses = $this->app->make(SchemaMigrator::class)->status(SchemaScope::Central, 'billium_owner');
        $byId = [];
        foreach ($statuses as $status) {
            $byId[$status->set->id()] = $status;
        }

        $modules = $this->app->make(ModuleRegistry::class);
        $lifecycles = [
            'platform' => SchemaLifecycle::Platform,
            'ledger' => SchemaLifecycle::Module,
            'usage' => SchemaLifecycle::Module,
            'schedule' => SchemaLifecycle::Module,
            'rating' => SchemaLifecycle::Module,
            'documents' => SchemaLifecycle::Module,
            'execution' => SchemaLifecycle::Module,
            'collection' => SchemaLifecycle::Module,
        ];

        foreach ($lifecycles as $module => $lifecycle) {
            $setId = 'axiomasoft/billium-core:billium-'.$module;
            self::assertArrayHasKey($setId, $byId);
            self::assertSame($lifecycle, $byId[$setId]->set->lifecycle, $setId);

            $descriptor = $modules->descriptor($module);
            self::assertNotNull($descriptor, $setId);

            $expected = array_map(static fn (MigrationIdentity $identity): string => $identity->id, $descriptor->migrationIdentities);
            $applied = $byId[$setId]->applied;
            sort($expected, SORT_STRING);
            sort($applied, SORT_STRING);
            self::assertNotEmpty($expected, $setId);
            self::assertSame($expected, $applied, $setId);
            self::assertSame([], $byId[$setId]->pending, $setId);
            self::assertSame([], $byId[$setId]->unknown, $setId);
        }
    }

    public function test_receipt_backfill_commits_batches_and_resumes_with_a_live_writer(): void
    {
        $owner = DB::connection('billium_owner');
        $owner->unprepared(<<<'SQL'
            INSERT INTO billium_idempotency_receipt
                (environment, seller_ref, command_kind, command_key, digest, outcome, completed_at, financial_scope, result)
            SELECT 'test', 'seller-a', 'platform.backfill_test', n::text, 'fixture', 'accepted', now(),
                '{"installationRef":"inst-test","sellerRef":"seller-a","environment":"test","intentOwnerNamespace":null,"sourceAuthority":null}'::jsonb,
                jsonb_build_object('class', 'fixture', 'body', jsonb_build_object('receiptRef', n::text))
            FROM generate_series(1, 1001) AS n;
            TRUNCATE billium_opaque_receipt_lookup;

            CREATE FUNCTION billium_test_interrupt_receipt_backfill() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
                IF NEW.receipt_ref = '1001' THEN
                    RAISE EXCEPTION 'fixture interrupts the second batch';
                END IF;
                RETURN NEW;
            END $$;
            CREATE TRIGGER billium_test_interrupt_receipt_backfill BEFORE INSERT ON billium_opaque_receipt_lookup
                FOR EACH ROW EXECUTE FUNCTION billium_test_interrupt_receipt_backfill();
            SQL);

        $previous = DB::getDefaultConnection();
        DB::setDefaultConnection('billium_owner');
        /** @var PackmanMigration $backfill */
        $backfill = require dirname(__DIR__, 2).'/database/migrations/platform/2026_12_02_100006_backfill_billium_opaque_receipt_lookup.php';
        try {
            try {
                $owner->transaction($backfill->up(...));
                self::fail('A historical backfill must reject an enclosing transaction.');
            } catch (LogicException $exception) {
                self::assertStringContainsString('outside Packman --modules', $exception->getMessage());
            }

            try {
                $backfill->up();
                self::fail('The second batch should fail.');
            } catch (QueryException $exception) {
                self::assertStringContainsString('fixture interrupts the second batch', $exception->getMessage());
            } finally {
                $owner->unprepared('DROP TRIGGER billium_test_interrupt_receipt_backfill ON billium_opaque_receipt_lookup; DROP FUNCTION billium_test_interrupt_receipt_backfill();');
            }
            self::assertSame(1000, $owner->scalar('SELECT count(*) FROM billium_opaque_receipt_lookup'));

            $writer = TestEnvironment::pdo(owner: true);
            $writer->beginTransaction();
            try {
                $writer->exec(<<<'SQL'
                    INSERT INTO billium_idempotency_receipt
                        (environment, seller_ref, command_kind, command_key, digest, outcome, completed_at, financial_scope, result)
                    VALUES ('test', 'seller-a', 'platform.backfill_test', 'concurrent', 'fixture', 'accepted', now(),
                        '{"installationRef":"inst-test","sellerRef":"seller-a","environment":"test","intentOwnerNamespace":null,"sourceAuthority":null}',
                        '{"class":"fixture","body":{"receiptRef":"concurrent"}}');
                    SQL);
                $backfill->up();
                self::assertSame(1001, $owner->scalar('SELECT count(*) FROM billium_opaque_receipt_lookup'));
                $writer->commit();
            } finally {
                if ($writer->inTransaction()) {
                    $writer->rollBack();
                }
            }
            self::assertSame(1002, $owner->scalar('SELECT count(*) FROM billium_opaque_receipt_lookup'));
        } finally {
            DB::setDefaultConnection($previous);
        }
    }
}
