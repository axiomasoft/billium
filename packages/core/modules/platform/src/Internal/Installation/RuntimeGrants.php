<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Installation;

use Billium\Core\Database\BilliumSchema;
use Illuminate\Support\Facades\DB;
use LogicException;
use Packman\Attributes\Internal;

/**
 * Grants of platform migrations to the restricted runtime role. The runtime role is the user of the
 * `billium.connection` connection; migrations run as the distinct schema owner. When both are the same role (a
 * deployment without the split) nothing is granted and the strong backstop is not claimed.
 */
#[Internal]
final readonly class RuntimeGrants
{
    /** A table or function with its identity argument types, optionally schema-qualified. */
    private const string TABLE_OBJECT = '/^(?:([a-z_][a-z0-9_]{0,62})\.)?([a-z_][a-z0-9_]*)$/';

    private const string FUNCTION_OBJECT = '/^FUNCTION\s+(?:([a-z_][a-z0-9_]{0,62})\.)?([a-z_][a-z0-9_]*\([a-z0-9_ ,\[\]]*\))$/';

    public function __construct(private string $runtimeConnection) {}

    public static function role(): ?string
    {
        $connection = app(self::class)->runtimeConnection;
        $user = DB::connection($connection)->getConfig('username');

        return is_string($user) && $user !== '' ? $user : null;
    }

    public static function grant(string $privileges, string $object): void
    {
        if (preg_match('/^[A-Z, ()a-z0-9_]+$/', $privileges) !== 1) {
            throw new LogicException("Unsafe runtime grant {$privileges} ON {$object}");
        }
        self::grantQualified($privileges, self::qualify($object));
    }

    public static function grantSchemaUsage(string $schema): void
    {
        self::grantQualified('USAGE', 'SCHEMA '.BilliumSchema::quoteIdentifier($schema));
    }

    private static function grantQualified(string $privileges, string $qualified): void
    {
        $role = self::role();
        if ($role === null) {
            return;
        }
        if (Rows::field(DB::selectOne('SELECT current_user AS name'), 'name') === $role) {
            return;
        }
        DB::connection()->getPdo()->exec('GRANT '.$privileges.' ON '.$qualified.' TO "'.str_replace('"', '""', $role).'"');
    }

    public static function revokeAll(string $object): void
    {
        $qualified = self::qualify($object);
        $role = self::role();
        if ($role === null) {
            return;
        }
        if (Rows::field(DB::selectOne('SELECT current_user AS name'), 'name') === $role) {
            return;
        }
        DB::connection()->getPdo()->exec('REVOKE ALL ON '.$qualified.' FROM "'.str_replace('"', '""', $role).'"');
    }

    private static function qualify(string $object): string
    {
        if (preg_match(self::TABLE_OBJECT, $object, $match) === 1) {
            $schema = $match[1] !== '' ? $match[1] : BilliumSchema::current();

            return BilliumSchema::quoteIdentifier($schema).'.'.$match[2];
        }
        if (preg_match(self::FUNCTION_OBJECT, $object, $match) === 1) {
            $schema = $match[1] !== '' ? $match[1] : BilliumSchema::current();

            return 'FUNCTION '.BilliumSchema::quoteIdentifier($schema).'.'.$match[2];
        }

        throw new LogicException("Unsafe runtime object {$object}");
    }
}
