<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Database;

use Illuminate\Database\Connection;
use LogicException;
use Packman\Attributes\Internal;

/**
 * Bounds one lock wait inside the current transaction and then gives the transaction its previous
 * `lock_timeout` back, so a host-configured timeout survives the bounded step.
 */
#[Internal]
final class TransactionLockTimeout
{
    /** Applies `$milliseconds` until restore() or the end of the transaction and returns the value it replaced. */
    public static function bound(Connection $db, int $milliseconds): string
    {
        // The materialized CTE reads the old value before set_config() replaces it in the same round trip.
        $row = $db->selectOne(<<<'SQL'
            WITH prior AS MATERIALIZED (SELECT current_setting('lock_timeout') AS previous)
            SELECT previous, set_config('lock_timeout', ?, true) AS applied FROM prior
            SQL, [$milliseconds.'ms']);
        $previous = is_object($row) ? ($row->previous ?? null) : null;
        if (! is_string($previous)) {
            throw new LogicException('lock_timeout could not be read');
        }

        return $previous;
    }

    public static function restore(Connection $db, string $previous): void
    {
        $db->selectOne("SELECT set_config('lock_timeout', ?, true)", [$previous]);
    }
}
