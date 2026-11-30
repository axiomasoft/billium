<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Import;

use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Database\RlsSessionContext;
use Closure;
use Illuminate\Database\Connection;
use Illuminate\Database\DatabaseManager;
use Packman\Attributes\Internal;

#[Internal]
final class ImportRls
{
    /**
     * @template T
     *
     * @param  Closure(Connection): T  $operation
     * @return T
     */
    public static function forCaller(
        DatabaseManager $databases,
        ?string $connectionName,
        Caller $caller,
        Closure $operation,
    ): mixed {
        return self::inScope($databases, $connectionName, $caller->installationRef, $caller->sellerRef, $caller->environment, $operation);
    }

    /**
     * @template T
     *
     * @param  Closure(Connection): T  $operation
     * @return T
     */
    public static function inScope(
        DatabaseManager $databases,
        ?string $connectionName,
        string $installationRef,
        string $sellerRef,
        string $environment,
        Closure $operation,
    ): mixed {
        $db = $databases->connection($connectionName);

        if ($db->transactionLevel() > 0) {
            RlsSessionContext::applyForValues($db, $installationRef, $sellerRef, $environment);

            return $operation($db);
        }

        return $db->transaction(static function () use ($db, $installationRef, $sellerRef, $environment, $operation): mixed {
            RlsSessionContext::applyForValues($db, $installationRef, $sellerRef, $environment);

            return $operation($db);
        });
    }
}
