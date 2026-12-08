<?php

declare(strict_types=1);

namespace Billium\Core\Database;

use Billium\Core\Configuration\BilliumOptions;
use Illuminate\Container\Container;
use Illuminate\Contracts\Config\Repository;
use Illuminate\Contracts\Database\Query\Expression as ExpressionContract;
use Illuminate\Database\Connection;
use Illuminate\Database\Grammar;
use LogicException;
use Packman\Attributes\Api;

/**
 * Resolves, validates, and quotes the configured PostgreSQL target schema for Billium objects.
 */
#[Api(since: '1.0')]
final readonly class BilliumSchema
{
    public const string DEFAULT_NAME = BilliumOptions::DEFAULT_SCHEMA;

    public const string IDENTIFIER_PATTERN = '/\A[a-z_][a-z0-9_]{0,62}\z/';

    public const string PLACEHOLDER = '__SCHEMA__';

    public static function isValid(string $schema): bool
    {
        return preg_match(self::IDENTIFIER_PATTERN, $schema) === 1 && ! str_starts_with($schema, 'pg_');
    }

    public static function assertValid(string $schema): string
    {
        if (! self::isValid($schema)) {
            throw new LogicException("Invalid PostgreSQL schema identifier: {$schema}");
        }

        return $schema;
    }

    public static function current(): string
    {
        $app = Container::getInstance();
        if ($app->resolved(BilliumOptions::class)) {
            return self::assertValid($app->make(BilliumOptions::class)->schema);
        }

        if ($app->bound($app->getAlias(Repository::class))) {
            $configured = $app->make(Repository::class)->get('billium.schema', self::DEFAULT_NAME);
            if (! is_string($configured)) {
                throw new LogicException('Billium schema must be a PostgreSQL identifier');
            }

            return self::assertValid($configured);
        }

        return self::DEFAULT_NAME;
    }

    public static function qualify(string $object, ?string $schema = null): string
    {
        $target = self::assertValid($schema ?? self::current());
        if (preg_match('/\A[a-z_][a-z0-9_]*\z/', $object) !== 1) {
            throw new LogicException("Invalid PostgreSQL object identifier: {$object}");
        }

        return $target.'.'.$object;
    }

    public static function quoteIdentifier(string $identifier): string
    {
        return '"'.str_replace('"', '""', self::assertValid($identifier)).'"';
    }

    public static function quoteQualified(string $object, ?string $schema = null): string
    {
        $target = self::assertValid($schema ?? self::current());
        if (preg_match('/\A[a-z_][a-z0-9_]*\z/', $object) !== 1) {
            throw new LogicException("Invalid PostgreSQL object identifier: {$object}");
        }

        return self::quoteIdentifier($target).'."'.$object.'"';
    }

    public static function sql(string $template, ?string $schema = null): string
    {
        $target = self::assertValid($schema ?? self::current());

        return str_replace([self::PLACEHOLDER, '{schema}'], $target, $template);
    }

    /**
     * @param  literal-string  $template
     */
    public static function raw(string $template, ?string $schema = null): ExpressionContract
    {
        $sql = self::sql($template, $schema);

        return new readonly class($sql) implements ExpressionContract
        {
            public function __construct(private string $sql) {}

            public function getValue(Grammar $grammar): string
            {
                return $this->sql;
            }
        };
    }

    public static function ensureExists(Connection $db, ?string $schema = null): string
    {
        $target = self::assertValid($schema ?? self::current());
        if ($target !== self::DEFAULT_NAME) {
            $exists = $db->scalar('SELECT 1 FROM pg_namespace WHERE nspname = ?', [$target]);
            if ($exists !== 1 && $exists !== true) {
                $db->getPdo()->exec('CREATE SCHEMA IF NOT EXISTS '.self::quoteIdentifier($target));
            }
        }

        return $target;
    }
}
