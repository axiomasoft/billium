<?php

declare(strict_types=1);

namespace Billium\Core\Tests\Unit\Database;

use Billium\Core\Configuration\BilliumOptions;
use Billium\Core\Data\Runner\LockRequest;
use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Database\OnlineDdl;
use Billium\Core\Enums\Runner\LockRank;
use Billium\Core\Internal\Runner\LockSet;
use Billium\Platform\Internal\Installation\BilliumSchema as InstallationSchema;
use Illuminate\Database\Connection;
use InvalidArgumentException;
use LogicException;
use PHPUnit\Framework\TestCase;

final class BilliumSchemaTest extends TestCase
{
    public function test_default_and_valid_schema_identifiers(): void
    {
        self::assertSame('public', BilliumSchema::DEFAULT_NAME);
        self::assertTrue(BilliumSchema::isValid('public'));
        self::assertTrue(BilliumSchema::isValid('billing'));
        self::assertTrue(BilliumSchema::isValid('billium_core_v2'));

        self::assertFalse(BilliumSchema::isValid(''));
        self::assertFalse(BilliumSchema::isValid('pg_catalog'));
        self::assertFalse(BilliumSchema::isValid('pg_temp_1'));
        self::assertFalse(BilliumSchema::isValid('Billing'));
        self::assertFalse(BilliumSchema::isValid('billing-v1'));
        self::assertFalse(BilliumSchema::isValid('billing; DROP SCHEMA public'));
        self::assertFalse(BilliumSchema::isValid('1billing'));

        self::assertSame('billing.billium_invoice', BilliumSchema::qualify('billium_invoice', 'billing'));
        self::assertSame('"billing"."billium_invoice"', BilliumSchema::quoteQualified('billium_invoice', 'billing'));
        self::assertSame(
            'SELECT * FROM billing.billium_invoice WHERE nspname = billing',
            BilliumSchema::sql('SELECT * FROM __SCHEMA__.billium_invoice WHERE nspname = {schema}', 'billing'),
        );
    }

    public function test_grant_targets_are_restricted_to_the_configured_schema(): void
    {
        $schema = InstallationSchema::schema();
        self::assertSame($schema.'.billium_invoice', InstallationSchema::qualify('billium_invoice'));
        self::assertSame("FUNCTION {$schema}.billium_lock(bigint[], text)", InstallationSchema::qualify("FUNCTION {$schema}.billium_lock(bigint[], text)"));
        foreach (['other.billium_invoice', 'FUNCTION other.billium_lock()', "billium_invoice\n", "FUNCTION {$schema}.billium_lock();"] as $invalid) {
            try {
                InstallationSchema::qualify($invalid);
                self::fail('Accepted an invalid grant target');
            } catch (LogicException $error) {
                self::assertStringContainsString('Unsafe runtime object', $error->getMessage());
            }
        }
        self::assertFalse(BilliumSchema::isValid("commerce\n"));
    }

    public function test_unqualified_index_build_targets_the_owner_even_with_a_different_search_path(): void
    {
        $connection = $this->createMock(Connection::class);
        $connection->method('transactionLevel')->willReturn(0);
        $connection->method('selectOne')->willReturnOnConsecutiveCalls(null, (object) ['indisvalid' => true]);
        $connection->expects(self::once())->method('statement')
            ->with('CREATE INDEX CONCURRENTLY idx ON "commerce".billium_invoice USING btree (id)');
        OnlineDdl::createIndexConcurrently($connection, 'idx', 'CREATE INDEX CONCURRENTLY idx ON billium_invoice USING btree (id)', schema: 'commerce');
    }

    public function test_assert_valid_rejects_unsafe_schema_identifiers(): void
    {
        $this->expectException(LogicException::class);
        BilliumSchema::assertValid('pg_internal');
    }

    public function test_options_support_custom_schema_with_validation(): void
    {
        $defaults = BilliumOptions::fromArray([]);
        self::assertSame('public', $defaults->schema);

        $custom = BilliumOptions::fromArray(['schema' => 'billing']);
        self::assertSame('billing', $custom->schema);

        $this->expectException(InvalidArgumentException::class);
        BilliumOptions::fromArray(['schema' => 'pg_toast']);
    }

    public function test_lock_set_uses_explicit_non_public_schema(): void
    {
        $statements = [];
        $locks = new LockSet(
            function (string $sql, array $bindings) use (&$statements): array {
                $statements[] = [$sql, $bindings];

                return [10];
            },
            new Caller('seller-1', 'live', 'inst-1', 'actor-1'),
            'billing',
        );

        $locks->acquire(new LockRequest(LockRank::Obligation, 'billium_obligation', [10]));

        self::assertCount(1, $statements);
        self::assertStringContainsString('FROM "billing"."billium_obligation"', $statements[0][0]);
        self::assertStringNotContainsString('"public".', $statements[0][0]);
    }

    public function test_online_ddl_rejects_mismatched_schema_in_concurrent_index_sql(): void
    {
        $connection = $this->createMock(Connection::class);
        $connection->method('transactionLevel')->willReturn(0);

        $this->expectException(LogicException::class);
        OnlineDdl::createIndexConcurrently(
            $connection,
            'billium_invoice_idx',
            'CREATE INDEX CONCURRENTLY billium_invoice_idx ON wrong_schema.billium_invoice (id)',
            schema: 'billing',
        );
    }

    public function test_online_ddl_accepts_non_public_schema_and_succeeds_when_valid(): void
    {
        $connection = $this->createMock(Connection::class);
        $connection->method('transactionLevel')->willReturn(0);
        $connection->method('scalar')->willReturn('2s');
        $connection->method('selectOne')->willReturnOnConsecutiveCalls(null, (object) ['indisvalid' => true]);
        $connection->expects(self::once())
            ->method('statement')
            ->with('CREATE INDEX CONCURRENTLY idx_custom ON billing.billium_invoice (id)');

        OnlineDdl::createIndexConcurrently(
            $connection,
            'idx_custom',
            'CREATE INDEX CONCURRENTLY idx_custom ON billing.billium_invoice (id)',
            schema: 'billing',
        );
    }
}
