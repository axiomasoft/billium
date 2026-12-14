<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class CommercialClient
{
    public function __construct(private SignedTransport $transport) {}

    public function publishPrice(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'commercial-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function bookRating(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'commercial-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function applyScheduleRevision(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'commercial-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function ensureOccurrence(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'commercial-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function correctOccurrenceUsage(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'commercial-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function quotePrice(string $sellerRef, int $authorityEpoch, array $input): array
    {
        return $this->transport->request('commercial-queries', $sellerRef, $authorityEpoch, [
            'query' => ['operation' => __FUNCTION__, 'input' => $input],
        ]);
    }
}
