<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class UsageClient
{
    public function __construct(private SignedTransport $transport) {}

    public function registerMetric(string $sellerRef, int $authorityEpoch, string $commandKey, array $metric, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $metric,
        );
    }

    public function ingestUsageFacts(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $factsV2): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $factsV2,
        );
    }

    public function correctUsageFact(string $sellerRef, int $authorityEpoch, string $commandKey, array $correction, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $correction,
        );
    }

    public function closeUsageWindow(string $sellerRef, int $authorityEpoch, string $commandKey, array $window, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $window,
        );
    }

    public function freezeWindowAggregate(string $sellerRef, int $authorityEpoch, string $commandKey, string $windowRef, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, compact('windowRef'),
        );
    }

    public function readWindowSummary(string $sellerRef, int $authorityEpoch, string $windowRef): array
    {
        return $this->transport->request('usage-queries', $sellerRef, $authorityEpoch, [
            'query' => ['operation' => __FUNCTION__, 'input' => compact('windowRef')],
        ]);
    }
}
