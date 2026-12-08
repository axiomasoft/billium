<?php

declare(strict_types=1);

namespace Billium\Core\Tests\Feature;

use Billium\Contracts\Contracts\Codec;
use Billium\Contracts\Data\Envelopes\FeedBootstrapRequest;
use Billium\Contracts\Data\Envelopes\UsageFactV2;
use Billium\Core\Configuration\BilliumOptions;
use Billium\Core\Data\Runner\LockRequest;
use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Database\OnlineDdl;
use Billium\Core\Database\RlsSessionContext;
use Billium\Core\Enums\Runner\LockRank;
use Billium\Core\Enums\Runner\LockScope;
use Billium\Core\Internal\Runner\LockSet;
use Billium\Core\Tests\Arch\MigrationTables;
use Billium\Core\Tests\Support\UsesFreshProfileDatabase;
use Billium\Ledger\Internal\Repositories\LedgerPrivileges;
use Billium\Platform\Contracts\Feed\EventFeed;
use Billium\Platform\Data\Feed\FeedScope;
use Billium\Platform\Data\Migration\RoutingScope;
use Billium\Platform\Internal\Installation\Rows;
use Billium\Platform\Internal\Outbox\EventFeedReader;
use Billium\Usage\Contracts\UsageAttribution;
use Billium\Usage\Data\AttributionSnapshot;
use Billium\Usage\Tests\Support\UsageFixtures;
use Billium\Usage\Tests\UsageTestCase;
use Illuminate\Database\Connection;
use Illuminate\Database\QueryException;
use Illuminate\Support\Str;
use PHPUnit\Framework\Attributes\Group;
use ReflectionClass;

#[Group('pg')]
final class SellerScopedRlsTest extends UsageTestCase
{
    use UsesFreshProfileDatabase;

    private const string SCHEMA = 'billing_test';

    protected function profileBootstrapSchema(): string
    {
        return BilliumSchema::DEFAULT_NAME;
    }

    protected function migratesFromEmptyDatabase(): bool
    {
        return true;
    }

    protected function defineEnvironment($app): void
    {
        parent::defineEnvironment($app);
        $app['config']->set('billium.schema', self::SCHEMA);
        $app['config']->set('database.connections.pgsql.search_path', 'public');
        $app['config']->set('database.connections.billium_owner.search_path', 'public');
    }

    public function test_shipped_eight_group_rls_isolates_all_table_classes_without_force(): void
    {
        $owner = self::connection('billium_owner');
        $runtime = self::connection('pgsql');
        $schema = BilliumSchema::current();
        self::assertSame(self::SCHEMA, $schema);
        self::assertSame('public', $runtime->scalar('SHOW search_path'));
        self::assertSame('public', $owner->scalar('SHOW search_path'));
        $owner->statement('DROP TABLE billium_test_effect');
        $this->assertCatalogIsolation($owner, $runtime);

        // 0. Every one of the 152 tables has ENABLE ROW LEVEL SECURITY and strictly NO FORCE ROW LEVEL SECURITY.
        $expectedTables = array_keys(MigrationTables::ownership(dirname(__DIR__, 2).'/database/migrations'));
        self::assertCount(152, $expectedTables);

        $rlsRows = $owner->select(
            "SELECT c.relname, c.relrowsecurity, c.relforcerowsecurity
               FROM pg_class c
               JOIN pg_namespace n ON n.oid = c.relnamespace
              WHERE n.nspname = ? AND c.relkind IN ('r', 'p') AND c.relname LIKE 'billium\\_%'
              ORDER BY c.relname",
            [$schema],
        );
        $actualFlags = [];
        foreach ($rlsRows as $rlsRow) {
            $actualFlags[(string) $rlsRow->relname] = [
                'enabled' => (bool) $rlsRow->relrowsecurity,
                'forced' => (bool) $rlsRow->relforcerowsecurity,
            ];
        }
        foreach ($expectedTables as $table) {
            self::assertArrayHasKey($table, $actualFlags, "Missing table {$schema}.{$table}");
            self::assertTrue($actualFlags[$table]['enabled'], "{$schema}.{$table} must enable RLS");
            self::assertFalse($actualFlags[$table]['forced'], "{$schema}.{$table} must not force RLS");
        }
        self::assertSame(count($expectedTables), count($actualFlags));
        $this->assertLiveLock($runtime, $owner);
        $this->assertConcurrentIndexRecovery($owner);

        config([
            'billium.feed.signing_key' => str_repeat('k', 32),
        ]);
        $this->application()->forgetInstance(BilliumOptions::class);

        // 1. Usage submission + replay under shipped RLS on runtime role
        $fact = UsageFixtures::fact();
        $first = $this->usage()->submitUsageFact($fact);
        $this->application()->instance(UsageAttribution::class, new class implements UsageAttribution
        {
            public function resolve(Caller $caller, UsageFactV2 $fact): ?AttributionSnapshot
            {
                return null;
            }
        });
        $replay = $this->usage()->submitUsageFact($fact);
        self::assertSame($first->receiptRef, $replay->receiptRef);

        // 2. EventFeedReader::openFeed + bootstrapSelectedFeed + read + bootstrap work under shipped RLS
        /** @var EventFeedReader $feed */
        $feed = $this->application()->make(EventFeed::class);
        $selection = $feed->openFeed(
            new FeedScope(self::INSTALLATION, 'seller-a', 'test', '1'),
            'events-2026-10-v1',
            ['billium.event.v1'],
            ['obligation.created.v1'],
        );
        $codec = new Codec;
        $bootstrapReq = $codec->decode($codec->canonicalize([
            'schema' => FeedBootstrapRequest::SCHEMA,
            'commandKey' => (string) Str::uuid(),
            'installationRef' => self::INSTALLATION,
            'sellerRef' => 'seller-a',
            'environment' => 'test',
            'subscriptionRef' => $selection->subscriptionRef,
            'selectionDigest' => $selection->selectionDigest,
        ]));
        self::assertInstanceOf(FeedBootstrapRequest::class, $bootstrapReq);
        $wireBootstrap = $feed->bootstrapSelectedFeed($bootstrapReq);
        self::assertSame($selection->subscriptionRef, $wireBootstrap->subscriptionRef);
        $directBootstrap = $feed->bootstrap($selection);
        self::assertSame($selection->subscriptionRef, $directBootstrap->selection->subscriptionRef);
        $page = $feed->read($selection);
        self::assertSame($selection->subscriptionRef, $page->subscriptionRef);

        // 3. Raw SELECT without set_config fails closed (0 rows) while Group D4 contracts remain readable
        self::assertSame(0, Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_usage_fact")));
        self::assertSame(0, Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_feed_subscription")));
        self::assertSame(0, Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_feed_bootstrap_lease")));
        self::assertSame(0, Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_installation_state")));
        self::assertGreaterThan(0, Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_event_contract")));

        // 4. Class D2a isolation: seller-a sees its subscription/pin; seller-b sees 0 rows
        $sellerASubs = $runtime->transaction(static function () use ($runtime, $schema): int {
            $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-a', true), set_config('billium.environment', 'test', true)", [self::INSTALLATION]);

            return Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_feed_subscription"));
        });
        $sellerBSubs = $runtime->transaction(static function () use ($runtime, $schema): int {
            $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-b', true), set_config('billium.environment', 'test', true)", [self::INSTALLATION]);

            return Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_feed_subscription"));
        });
        $sellerBPins = $runtime->transaction(static function () use ($runtime, $schema): int {
            $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-b', true), set_config('billium.environment', 'test', true)", [self::INSTALLATION]);

            return Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_feed_bootstrap_lease"));
        });
        self::assertSame(1, $sellerASubs);
        self::assertSame(0, $sellerBSubs);
        self::assertSame(0, $sellerBPins);

        // 5. Group D2b (RoutingScope::key() digest + intent_owner_namespace GUC) isolates routes accurately
        $scopeA = new RoutingScope(self::INSTALLATION, 'test', 'seller-a', 'billing-a');
        $owner->table(BilliumSchema::qualify('billium_authority_route'))->insertOrIgnore([
            'scope_key' => $scopeA->key(),
            'executor_ref' => 'exec-a',
            'routing_epoch' => 1,
        ]);
        $runtimeRole = BilliumSchema::quoteIdentifier(self::text($runtime->scalar('SELECT current_user')));
        $owner->statement("GRANT SELECT ON {$schema}.billium_authority_route TO {$runtimeRole}");
        try {
            $d2bVisible = $runtime->transaction(static function () use ($runtime, $schema): int {
                $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-a', true), set_config('billium.environment', 'test', true), set_config('billium.intent_owner_namespace', 'billing-a', true)", [self::INSTALLATION]);

                return Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_authority_route"));
            });
            $d2bWrongNamespace = $runtime->transaction(static function () use ($runtime, $schema): int {
                $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-a', true), set_config('billium.environment', 'test', true), set_config('billium.intent_owner_namespace', 'billing-b', true)", [self::INSTALLATION]);

                return Rows::int($runtime->scalar("SELECT count(*) FROM {$schema}.billium_authority_route"));
            });
        } finally {
            $owner->statement("REVOKE SELECT ON {$schema}.billium_authority_route FROM {$runtimeRole}");
        }
        self::assertSame(1, $d2bVisible);
        self::assertSame(0, $d2bWrongNamespace);

        // 6. INSERT with foreign seller_ref / D4 contract write is blocked by WITH CHECK / default-deny (42501)
        try {
            $runtime->transaction(static function () use ($runtime, $schema): void {
                $runtime->selectOne("SELECT set_config('billium.installation_ref', ?, true), set_config('billium.seller_ref', 'seller-a', true), set_config('billium.environment', 'test', true)", [self::INSTALLATION]);
                $runtime->insert(
                    "INSERT INTO {$schema}.billium_feed_command_lease(lease_key,installation_ref,seller_ref,environment,lease_token,lease_epoch,owner_ref,lease_until) VALUES (?,'inst','seller-b','test',?,1,'x',clock_timestamp() + interval '5 seconds')",
                    ['sha256:'.str_repeat('c', 64), str_repeat('a', 48)],
                );
            });
            self::fail('Expected 42501 on foreign seller_ref INSERT under WITH CHECK');
        } catch (QueryException $e) {
            self::assertSame('42501', $e->getCode());
        }

        try {
            $runtime->insert("INSERT INTO {$schema}.billium_event_contract DEFAULT VALUES");
            self::fail('Expected 42501 on billium_event_contract INSERT');
        } catch (QueryException $e) {
            self::assertSame('42501', $e->getCode());
        }

        // 7. Table owner (`billium_owner`) sees all rows seamlessly without FORCE RLS
        self::assertGreaterThan(0, Rows::int($owner->scalar("SELECT count(*) FROM {$schema}.billium_usage_fact")));
    }

    private function assertCatalogIsolation(Connection $owner, Connection $runtime): void
    {
        self::assertSame(0, $owner->scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public' AND starts_with(tablename, 'billium_')"));
        self::assertSame(0, $owner->scalar(<<<'SQL'
            SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
            WHERE starts_with(p.proname, 'billium_') AND (
                n.nspname = 'public'
                OR (n.nspname = ? AND concat_ws(' ', p.prosrc, array_to_string(p.proconfig, ' ')) ~* '("public"|public)\.')
            )
            SQL, [self::SCHEMA]));
        self::assertSame(0, $owner->scalar(<<<'SQL'
            SELECT count(*) FROM pg_policies
            WHERE starts_with(tablename, 'billium_') AND (
                schemaname = 'public'
                OR (schemaname = ? AND concat_ws(' ', qual, with_check) ~* '("public"|public)\.')
            )
            SQL, [self::SCHEMA]));
        $groups = $owner->select(<<<'SQL'
            SELECT CASE
                WHEN cmd = 'SELECT' AND qual = 'true' THEN 'D4'
                WHEN cmd <> 'ALL' OR qual IS DISTINCT FROM with_check THEN 'unexpected'
                WHEN qual LIKE '%sha256%' THEN 'D2b'
                WHEN qual LIKE '%source_scope%' THEN 'D2a'
                WHEN qual LIKE '%EXISTS%' THEN 'D3'
                WHEN qual LIKE '%billium.installation_ref%' AND qual LIKE '%billium.seller_ref%' THEN 'A'
                WHEN qual LIKE '%billium.installation_ref%' THEN 'C'
                WHEN qual LIKE '%billium.environment%' THEN 'B'
                WHEN qual LIKE '%billium.seller_ref%' THEN 'D1'
                ELSE 'unexpected'
            END AS policy_group, count(*) AS policies
            FROM pg_policies WHERE schemaname = ?
            GROUP BY 1 ORDER BY 1
            SQL, [self::SCHEMA]);
        self::assertSame(
            ['A' => 59, 'B' => 60, 'C' => 5, 'D1' => 1, 'D2a' => 3, 'D2b' => 2, 'D3' => 20, 'D4' => 3],
            array_column($groups, 'policies', 'policy_group'),
        );

        // LedgerPrivileges owns this allowlist. Every entry must have exactly one callable, guarded routine.
        $routines = (new ReflectionClass(LedgerPrivileges::class))->getConstant('ROUTINES');
        self::assertIsArray($routines);
        self::assertCount(28, $routines);
        $execute = $runtime->select(<<<'SQL'
            SELECT p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace
            WHERE n.nspname = ? AND p.proname = ANY(?::text[]) AND p.prosecdef
              AND has_function_privilege(p.oid, 'EXECUTE')
              AND NOT has_function_privilege('public', p.oid, 'EXECUTE')
            SQL, [self::SCHEMA, '{'.implode(',', $routines).'}']);
        self::assertEqualsCanonicalizing($routines, array_column($execute, 'proname'));
    }

    private function assertLiveLock(Connection $runtime, Connection $owner): void
    {
        $caller = $this->callers->current();
        $runtime->transaction(static function () use ($runtime, $owner, $caller): void {
            RlsSessionContext::apply($runtime, $caller);
            $locks = new LockSet(
                static fn (string $sql, array $bindings): array => array_map(self::text(...), array_column($runtime->select($sql, $bindings), 'lock_key')),
                $caller,
            );
            self::assertSame(['ledger'], $locks->acquire(new LockRequest(
                LockRank::ModuleAdmission, 'billium_module_state', ['ledger'],
                scope: LockScope::Installation, keyColumn: 'module_id',
            )));

            try {
                $owner->select('SELECT module_id FROM billing_test.billium_module_state WHERE installation_ref = ? AND module_id = ? FOR UPDATE NOWAIT', [$caller->installationRef, 'ledger']);
                self::fail('The runtime transaction must hold the row lock');
            } catch (QueryException $error) {
                self::assertSame('55P03', $error->getCode());
            }
        });
    }

    private function assertConcurrentIndexRecovery(Connection $owner): void
    {
        $index = 'billium_contract_status_recovery_test_idx';
        $table = BilliumSchema::quoteQualified('billium_event_contract');
        $valid = static fn (): mixed => $owner->scalar(
            'SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass(?)',
            [self::SCHEMA.'.'.$index],
        );
        try {
            try {
                $owner->statement("CREATE UNIQUE INDEX CONCURRENTLY {$index} ON {$table} (status)");
                self::fail('The seeded contracts must leave an invalid unique index');
            } catch (QueryException $error) {
                self::assertSame('23505', $error->getCode());
            }
            self::assertFalse($valid());
            OnlineDdl::createIndexConcurrently($owner, $index, "CREATE INDEX CONCURRENTLY {$index} ON {$table} (status)");
            self::assertTrue($valid());
        } finally {
            $owner->statement('DROP INDEX CONCURRENTLY IF EXISTS '.BilliumSchema::quoteQualified($index));
        }
    }
}
