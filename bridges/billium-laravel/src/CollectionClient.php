<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class CollectionClient
{
    public function __construct(private SignedTransport $transport) {}

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function consent(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'collection-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function dunning(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'collection-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function runReminder(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'collection-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /** @return array<string, mixed> */
    public function readDunningCase(string $sellerRef, int $authorityEpoch, string $caseRef, ?int $stepNo = null): array
    {
        return $this->transport->request('collection-queries', $sellerRef, $authorityEpoch, [
            'query' => compact('caseRef', 'stepNo'),
        ]);
    }
}
