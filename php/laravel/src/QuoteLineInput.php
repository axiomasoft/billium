<?php

declare(strict_types=1);

namespace Billium\Laravel;

final readonly class QuoteLineInput
{
    public function __construct(
        public string $lineRef,
        public MinorMoney $baseAmount,
        public string $quantity,
        public string $numerator,
        public string $denominator,
        public string $roundingMode,
        public string $taxRegime,
        public string $revrecPolicy,
        public ?string $taxExemptionBasis = null,
    ) {}

    /** @return array<string, mixed> */
    public function fields(): array
    {
        $fields = [
            'line_ref' => $this->lineRef,
            'base_amount' => $this->baseAmount->fields(),
            'quantity' => $this->quantity,
            'numerator' => $this->numerator,
            'denominator' => $this->denominator,
            'rounding_mode' => $this->roundingMode,
            'tax_regime' => $this->taxRegime,
            'revrec_policy' => $this->revrecPolicy,
        ];
        if ($this->taxExemptionBasis !== null) {
            $fields['tax_exemption_basis'] = $this->taxExemptionBasis;
        }

        return $fields;
    }
}
