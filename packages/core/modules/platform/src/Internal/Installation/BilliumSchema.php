<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Installation;

use Billium\Core\Database\BilliumSchema as OwnerSchema;
use LogicException;
use Packman\Attributes\Internal;

#[Internal]
final class BilliumSchema
{
    public static function schema(): string
    {
        return OwnerSchema::current();
    }

    public static function qualify(string $object): string
    {
        $schema = self::schema();
        $prefix = '(?:'.preg_quote($schema, '/').'\.)?';
        if (preg_match('/\A'.$prefix.'([a-z_][a-z0-9_]*)\z/', $object, $match) === 1) {
            return $schema.'.'.$match[1];
        }
        if (preg_match('/\AFUNCTION '.$prefix.'([a-z_][a-z0-9_]*\([a-z0-9_ ,\[\]]*\))\z/', $object, $match) === 1) {
            return 'FUNCTION '.$schema.'.'.$match[1];
        }

        throw new LogicException("Unsafe runtime object {$object}");
    }
}
