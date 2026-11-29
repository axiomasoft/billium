<?php

declare(strict_types=1);

namespace Billium\Core\Configuration;

use Packman\Attributes\Api;
use Packman\Config\Laravel\ConfigurationValidator;

/**
 * Compiled configuration for inbox custody retries.
 */
#[Api(since: '1.0')]
final readonly class InboxOptions
{
    public function __construct(
        public int $retryBackoffSeconds = 5,
        public int $retryBudget = 10,
    ) {}

    public static function fromSection(mixed $raw, string $path, ConfigurationValidator $validator): self
    {
        if (! is_array($raw)) {
            $validator->add($path, 'must be an associative array');

            return new self;
        }

        $validator->rejectUnknownKeys($raw, [
            'retry_backoff_seconds',
            'retry_budget',
        ], $path);

        $backoff = $raw['retry_backoff_seconds'] ?? 5;
        if (! is_int($backoff) || $backoff < 0) {
            $validator->add($path.'.retry_backoff_seconds', 'must be an integer >= 0');
            $backoff = 5;
        }

        $budget = $raw['retry_budget'] ?? 10;
        if (! is_int($budget) || $budget < 1) {
            $validator->add($path.'.retry_budget', 'must be an integer >= 1');
            $budget = 10;
        }

        return new self(
            retryBackoffSeconds: $backoff,
            retryBudget: $budget,
        );
    }
}
