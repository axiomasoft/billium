<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class ReceivablesClient
{
    public function __construct(private SignedTransport $transport) {}

    public function issueInvoiceForObligation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function declareSettlementIntent(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function adjustObligation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function issueCreditNote(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    public function reverseAllocation(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'receivable-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }
}
