<?php

declare(strict_types=1);

namespace Billium\Core\Database;

use Illuminate\Database\Connection;
use Illuminate\Database\QueryException;
use LogicException;
use Packman\Attributes\Api;
use RuntimeException;

/**
 * Builds an index on a live table without blocking writes.
 *
 * Run from a migration with `$withinTransaction = false`: CREATE INDEX CONCURRENTLY cannot run inside a
 * transaction. A build that was interrupted leaves an invalid index behind; the next call drops it and
 * builds it again, so the method is safe to re-run after a crash.
 */
#[Api(since: '1.0')]
final readonly class OnlineDdl
{
    /**
     * Creates `<schema>.<indexName>` with `$createSql` and returns once `pg_index.indisvalid` is true.
     *
     * `$createSql` must be a `CREATE [UNIQUE] INDEX CONCURRENTLY` statement for `$indexName`. Each attempt
     * runs under `lock_timeout = $lockTimeoutMs`; a lock timeout (SQLSTATE 55P03) is retried with jittered
     * exponential backoff up to `$maxRetries` attempts. Any other error is rethrown. The session's previous
     * `lock_timeout` is restored after every attempt.
     *
     * @throws LogicException when called inside a transaction or with an invalid identifier or statement
     * @throws QueryException when the build fails for a reason other than a lock timeout, or on the last attempt
     * @throws RuntimeException when the index is still not valid after the last attempt
     */
    public static function createIndexConcurrently(
        Connection $db,
        string $indexName,
        string $createSql,
        int $lockTimeoutMs = 2000,
        int $maxRetries = 5,
        ?string $schema = null,
    ): void {
        if ($db->transactionLevel() !== 0) {
            throw new LogicException('OnlineDdl::createIndexConcurrently() must run outside a transaction ($withinTransaction = false).');
        }
        if (preg_match('/\A[a-zA-Z_][a-zA-Z0-9_]{0,62}\z/', $indexName) !== 1) {
            throw new LogicException('Invalid index identifier.');
        }
        $targetSchema = BilliumSchema::assertValid($schema ?? BilliumSchema::current());
        $identifier = '(?:"[a-zA-Z_][a-zA-Z0-9_]*"|[a-zA-Z_][a-zA-Z0-9_]*)';
        $pattern = '/\A\s*(?i:CREATE\s+(?:UNIQUE\s+)?INDEX\s+CONCURRENTLY\s+(?:IF\s+NOT\s+EXISTS\s+)?)'
            .'(?<index>'.$identifier.')\s+(?i:ON)\s+(?:(?<schema>'.$identifier.')\.)?(?<table>'.$identifier.')(?=\s*\(|\s+(?i:USING)\s+)/';
        if (preg_match($pattern, $createSql, $match, PREG_OFFSET_CAPTURE) !== 1
            || self::identifierValue($match['index'][0]) !== $indexName
            || ($match['schema'][0] !== '' && self::identifierValue($match['schema'][0]) !== $targetSchema)) {
            throw new LogicException("OnlineDdl::createIndexConcurrently() needs a CREATE INDEX CONCURRENTLY statement for {$indexName}.");
        }
        if ($match['schema'][0] === '') {
            $createSql = substr_replace($createSql, BilliumSchema::quoteIdentifier($targetSchema).'.', $match['table'][1], 0);
        }

        $attempts = max(1, $maxRetries);
        $previousLockTimeout = self::currentLockTimeout($db);
        for ($attempt = 1; $attempt <= $attempts; $attempt++) {
            $status = self::indexStatus($db, $indexName, $targetSchema);
            if ($status === true) {
                return;
            }
            if ($status === false) {
                $db->statement('DROP INDEX CONCURRENTLY IF EXISTS '.BilliumSchema::quoteIdentifier($targetSchema).'."'.$indexName.'"');
            }

            try {
                $db->select("SELECT set_config('lock_timeout', ?, false)", [max(100, $lockTimeoutMs).'ms'], false);
                $db->statement($createSql);
                if (self::indexStatus($db, $indexName, $targetSchema) === true) {
                    return;
                }
            } catch (QueryException $e) {
                if ($e->getCode() !== '55P03' || $attempt === $attempts) {
                    throw $e;
                }
                $backoffUs = min(500_000, 25_000 * (2 ** ($attempt - 1))) + random_int(0, 25_000);
                usleep($backoffUs);
            } finally {
                $db->select("SELECT set_config('lock_timeout', ?, false)", [$previousLockTimeout], false);
            }
        }

        if (self::indexStatus($db, $indexName, $targetSchema) !== true) {
            throw new RuntimeException("Index {$indexName} failed to reach pg_index.indisvalid = true.");
        }
    }

    private static function identifierValue(string $identifier): string
    {
        return str_starts_with($identifier, '"') ? trim($identifier, '"') : strtolower($identifier);
    }

    private static function currentLockTimeout(Connection $db): string
    {
        $value = $db->scalar("SELECT current_setting('lock_timeout')", [], false);

        return is_string($value) ? $value : '0';
    }

    private static function indexStatus(Connection $db, string $indexName, string $schema): ?bool
    {
        $row = $db->selectOne(<<<'SQL'
            SELECT i.indisvalid
            FROM pg_index i
            JOIN pg_class c ON c.oid = i.indexrelid
            JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = ?
              AND c.relname = ?
            SQL, [$schema, $indexName], false);

        if ($row === null) {
            return null;
        }

        $data = (array) $row;

        return (bool) ($data['indisvalid'] ?? false);
    }
}
