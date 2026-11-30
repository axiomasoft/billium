<?php

declare(strict_types=1);

namespace Billium\Collection\Internal\Support;

use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Database\RlsSessionContext;
use Closure;
use Illuminate\Database\Connection;
use Illuminate\Database\DatabaseManager;
use Packman\Attributes\Internal;

#[Internal]
final readonly class CollectionRls
{
    /**
     * @template T
     *
     * @param  Closure(Connection): T  $read
     * @return T
     */
    public static function inScope(DatabaseManager $databases, ?string $connectionName, Caller $caller, Closure $read): mixed
    {
        $db = $databases->connection($connectionName);
        if ($db->transactionLevel() > 0) {
            RlsSessionContext::apply($db, $caller);

            return $read($db);
        }

        return $db->transaction(static function () use ($db, $caller, $read): mixed {
            RlsSessionContext::apply($db, $caller);

            return $read($db);
        });
    }
}
