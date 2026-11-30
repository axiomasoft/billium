<?php

declare(strict_types=1);

namespace Billium\Documents\Internal\Support;

use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Database\RlsSessionContext;
use Closure;
use Illuminate\Database\Connection;
use Illuminate\Database\DatabaseManager;
use Packman\Attributes\Internal;

#[Internal]
final class DocumentRls
{
    /**
     * @template T
     *
     * @param  Closure(Connection): T  $read
     * @return T
     */
    public static function inScope(
        DatabaseManager $databases,
        ?string $connectionName,
        Caller $caller,
        Closure $read,
    ): mixed {
        return self::forValues($databases, $connectionName, $caller->sellerRef, $caller->environment, $read, $caller->installationRef);
    }

    /**
     * @template T
     *
     * @param  Closure(Connection): T  $read
     * @return T
     */
    public static function forValues(
        DatabaseManager $databases,
        ?string $connectionName,
        string $sellerRef,
        string $environment,
        Closure $read,
        string $installationRef = '',
    ): mixed {
        $db = $databases->connection($connectionName);

        if ($db->transactionLevel() > 0) {
            if ($installationRef === '') {
                $existing = $db->selectOne("SELECT nullif(current_setting('billium.installation_ref', true), '') AS installation_ref");
                if (is_object($existing) && is_string($existing->installation_ref ?? null)) {
                    $installationRef = $existing->installation_ref;
                }
            }
            RlsSessionContext::applyForValues($db, $installationRef, $sellerRef, $environment);

            return $read($db);
        }

        return $db->transaction(static function () use ($db, $installationRef, $sellerRef, $environment, $read): mixed {
            RlsSessionContext::applyForValues($db, $installationRef, $sellerRef, $environment);

            return $read($db);
        });
    }
}
