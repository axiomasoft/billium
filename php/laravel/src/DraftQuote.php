<?php

declare(strict_types=1);

namespace Billium\Laravel;

final readonly class DraftQuote
{
    /** @param list<QuoteLineInput> $lines */
    public function __construct(
        public string $billingAccountRef,
        public string $sourceRevision,
        public string $currency,
        public string $periodStart,
        public string $periodEnd,
        public array $lines,
        public ?string $ttlSeconds = null,
    ) {}

    /** @return array<string, mixed> */
    public function fields(): array
    {
        $fields = [
            'billing_account_ref' => $this->billingAccountRef,
            'source_revision' => $this->sourceRevision,
            'currency' => $this->currency,
            'period_start' => $this->periodStart,
            'period_end' => $this->periodEnd,
            'lines' => array_map(static fn (QuoteLineInput $line): array => $line->fields(), $this->lines),
        ];
        if ($this->ttlSeconds !== null) {
            $fields['ttl_seconds'] = $this->ttlSeconds;
        }

        return $fields;
    }
}
