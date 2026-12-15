<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\JsonObject;

final readonly class QuoteLine
{
    private function __construct(
        public string $lineRef,
        public MinorMoney $baseAmount,
        public string $quantity,
        public string $numerator,
        public string $denominator,
        public string $roundingMode,
        public MinorMoney $amount,
        public string $taxRegime,
        public ?string $taxExemptionBasis,
        public string $revrecPolicy,
    ) {}

    /** @internal */
    public static function decode(JsonObject $body): self
    {
        return new self(
            $body->string('line_ref'),
            MinorMoney::decode($body->object('base_amount')),
            $body->string('quantity'),
            $body->string('numerator'),
            $body->string('denominator'),
            $body->string('rounding_mode'),
            MinorMoney::decode($body->object('amount')),
            $body->string('tax_regime'),
            $body->optionalString('tax_exemption_basis'),
            $body->string('revrec_policy'),
        );
    }
}
