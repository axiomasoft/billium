<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class ReceivablesClient
{
    public function __construct(private SignedTransport $transport) {}

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function issueInvoiceForObligation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function declareSettlementIntent(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function adjustObligation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function issueCreditNote(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function reverseAllocation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }
}
