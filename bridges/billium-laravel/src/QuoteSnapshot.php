<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\JsonObject;

final readonly class QuoteSnapshot
{
    /** @param list<QuoteLine> $lines */
    private function __construct(
        public string $quoteId,
        public string $state,
        public string $revisionDigest,
        public string $billingAccountRef,
        public string $sourceRevision,
        public string $currency,
        public string $periodStart,
        public string $periodEnd,
        public string $createdAt,
        public string $expiresAt,
        public ?string $acceptedAt,
        public ?string $bookedAt,
        public ?string $chargeId,
        public array $lines,
        public MinorMoney $totalAmount,
        public bool $replayed,
    ) {}

    /** @internal */
    public static function decode(JsonObject $body): self
    {
        return new self(
            $body->string('quote_id'),
            $body->string('state'),
            $body->string('revision_digest'),
            $body->string('billing_account_ref'),
            $body->string('source_revision'),
            $body->string('currency'),
            $body->string('period_start'),
            $body->string('period_end'),
            $body->string('created_at'),
            $body->string('expires_at'),
            $body->optionalString('accepted_at'),
            $body->optionalString('booked_at'),
            $body->optionalString('charge_id'),
            array_map(QuoteLine::decode(...), $body->objectList('lines')),
            MinorMoney::decode($body->object('total_amount')),
            $body->boolean('replayed'),
        );
    }
}
