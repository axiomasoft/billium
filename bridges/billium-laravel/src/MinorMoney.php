<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\JsonObject;
use InvalidArgumentException;

final readonly class MinorMoney
{
    private function __construct(public string $minor, public string $currency) {}

    public static function of(string $minor, string $currency): self
    {
        if (preg_match('/\A(?:0|-?[1-9][0-9]*)\z/', $minor) !== 1
            || preg_match('/\A[A-Z]{3}\z/', $currency) !== 1) {
            throw new InvalidArgumentException('Expected canonical minor-unit string and ISO 4217 currency.');
        }

        return new self($minor, $currency);
    }

    /** @return array{currency: string, minor: string} */
    public function fields(): array
    {
        return ['currency' => $this->currency, 'minor' => $this->minor];
    }

    /** @internal */
    public static function decode(JsonObject $body): self
    {
        return self::of($body->string('minor'), $body->string('currency'));
    }
}
