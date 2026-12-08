<?php

declare(strict_types=1);

namespace Billium\Core\Internal\Database;

use Billium\Core\Database\BilliumSchema;
use Illuminate\Database\Connection;
use LogicException;
use Packman\Attributes\Internal;

/**
 * Generates and applies fail-closed PostgreSQL row-level security policies across Billium tables.
 * Uses ENABLE ROW LEVEL SECURITY without FORCE so owner roles and SECURITY DEFINER ledger routines
 * operate cleanly while non-owner runtime roles remain strictly isolated by `billium.*` session GUCs.
 */
#[Internal]
final readonly class BilliumRls
{
    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupA(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = <<<'SQL'
            installation_ref = (SELECT NULLIF(pg_catalog.current_setting('billium.installation_ref', true), ''))
            AND seller_ref = (SELECT NULLIF(pg_catalog.current_setting('billium.seller_ref', true), ''))
            AND environment = (SELECT NULLIF(pg_catalog.current_setting('billium.environment', true), ''))
            SQL;

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupB(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = <<<'SQL'
            seller_ref = (SELECT NULLIF(pg_catalog.current_setting('billium.seller_ref', true), ''))
            AND environment = (SELECT NULLIF(pg_catalog.current_setting('billium.environment', true), ''))
            SQL;

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupC(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = "installation_ref = (SELECT NULLIF(pg_catalog.current_setting('billium.installation_ref', true), ''))";

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupD1(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = "seller_ref = (SELECT NULLIF(pg_catalog.current_setting('billium.seller_ref', true), ''))";

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupD2a(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = <<<'SQL'
            (source_scope::jsonb->>'installationRef') = (SELECT NULLIF(pg_catalog.current_setting('billium.installation_ref', true), ''))
            AND (source_scope::jsonb->>'sellerRef') = (SELECT NULLIF(pg_catalog.current_setting('billium.seller_ref', true), ''))
            AND (source_scope::jsonb->>'environment') = (SELECT NULLIF(pg_catalog.current_setting('billium.environment', true), ''))
            SQL;

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupD2b(Connection $db, array $tables, ?string $schema = null): void
    {
        $predicate = <<<'SQL'
            (SELECT NULLIF(pg_catalog.current_setting('billium.installation_ref', true), '')) IS NOT NULL
            AND (SELECT NULLIF(pg_catalog.current_setting('billium.seller_ref', true), '')) IS NOT NULL
            AND (SELECT NULLIF(pg_catalog.current_setting('billium.environment', true), '')) IS NOT NULL
            AND (SELECT NULLIF(pg_catalog.current_setting('billium.intent_owner_namespace', true), '')) IS NOT NULL
            AND scope_key = (
                SELECT 'sha256:' || encode(
                    pg_catalog.sha256(
                        convert_to(
                            '{"environment":' || pg_catalog.to_json(NULLIF(pg_catalog.current_setting('billium.environment', true), ''))::text
                            || ',"installationRef":' || pg_catalog.to_json(NULLIF(pg_catalog.current_setting('billium.installation_ref', true), ''))::text
                            || ',"intentOwnerNamespace":' || pg_catalog.to_json(NULLIF(pg_catalog.current_setting('billium.intent_owner_namespace', true), ''))::text
                            || ',"sellerRef":' || pg_catalog.to_json(NULLIF(pg_catalog.current_setting('billium.seller_ref', true), ''))::text
                            || '}',
                            'UTF8'
                        )
                    ),
                    'hex'
                )
            )
            SQL;

        self::applyUniform($db, $tables, $predicate, $schema);
    }

    /**
     * @param  non-empty-array<string, literal-string>  $parentJoins  table name => SQL EXISTS predicate template with __SCHEMA__
     */
    public static function groupD3(Connection $db, array $parentJoins, ?string $schema = null): void
    {
        $target = BilliumSchema::assertValid($schema ?? BilliumSchema::current());
        $statements = [];
        foreach ($parentJoins as $table => $predicateTemplate) {
            $predicate = BilliumSchema::sql($predicateTemplate, $target);
            $statements[] = self::policyDdl($table, $predicate, $target);
        }

        $db->getPdo()->exec(implode("\n", $statements));
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    public static function groupD4(Connection $db, array $tables, ?string $schema = null): void
    {
        $target = BilliumSchema::assertValid($schema ?? BilliumSchema::current());
        $statements = [];
        foreach ($tables as $table) {
            $qualified = BilliumSchema::quoteQualified($table, $target);
            $policy = self::policyIdentifier('rls_'.$table.'_select');
            $statements[] = <<<SQL
                ALTER TABLE {$qualified} ENABLE ROW LEVEL SECURITY;
                ALTER TABLE {$qualified} NO FORCE ROW LEVEL SECURITY;
                DROP POLICY IF EXISTS {$policy} ON {$qualified};
                CREATE POLICY {$policy} ON {$qualified} AS PERMISSIVE FOR SELECT USING (true);
                SQL;
        }

        $db->getPdo()->exec(implode("\n", $statements));
    }

    /**
     * @param  non-empty-list<string>  $tables
     */
    private static function applyUniform(Connection $db, array $tables, string $predicate, ?string $schema): void
    {
        $target = BilliumSchema::assertValid($schema ?? BilliumSchema::current());
        $statements = [];
        foreach ($tables as $table) {
            $statements[] = self::policyDdl($table, $predicate, $target);
        }

        $db->getPdo()->exec(implode("\n", $statements));
    }

    private static function policyDdl(string $table, string $predicate, string $schema): string
    {
        $qualified = BilliumSchema::quoteQualified($table, $schema);
        $policy = self::policyIdentifier('rls_'.$table);

        return <<<SQL
            ALTER TABLE {$qualified} ENABLE ROW LEVEL SECURITY;
            ALTER TABLE {$qualified} NO FORCE ROW LEVEL SECURITY;
            DROP POLICY IF EXISTS {$policy} ON {$qualified};
            CREATE POLICY {$policy} ON {$qualified} AS PERMISSIVE FOR ALL USING ({$predicate}) WITH CHECK ({$predicate});
            SQL;
    }

    private static function policyIdentifier(string $name): string
    {
        if (strlen($name) > 63 || ! BilliumSchema::isValid($name)) {
            throw new LogicException("Invalid PostgreSQL RLS policy identifier: {$name}");
        }

        return BilliumSchema::quoteIdentifier($name);
    }
}
