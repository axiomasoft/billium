<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class UsageClient
{
    public function __construct(private SignedTransport $transport) {}

    /**
     * @param array<string, mixed> $metric
     * @return array<string, mixed>
     */
    public function registerMetric(string $sellerRef, int $authorityEpoch, string $commandKey, array $metric, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $metric,
        );
    }

    /**
     * @param list<array<string, mixed>> $factsV2
     * @return array<string, mixed>
     */
    public function ingestUsageFacts(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $factsV2): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $factsV2,
        );
    }

    /**
     * @param array<string, mixed> $correction
     * @return array<string, mixed>
     */
    public function correctUsageFact(string $sellerRef, int $authorityEpoch, string $commandKey, array $correction, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $correction,
        );
    }

    /**
     * @param array<string, mixed> $window
     * @return array<string, mixed>
     */
    public function closeUsageWindow(string $sellerRef, int $authorityEpoch, string $commandKey, array $window, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $window,
        );
    }

    /** @return array<string, mixed> */
    public function freezeWindowAggregate(string $sellerRef, int $authorityEpoch, string $commandKey, string $windowRef, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'usage-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, compact('windowRef'),
        );
    }

    /** @return array<string, mixed> */
    public function readWindowSummary(string $sellerRef, int $authorityEpoch, string $windowRef): array
    {
        return $this->transport->request('usage-queries', $sellerRef, $authorityEpoch, [
            'query' => ['operation' => __FUNCTION__, 'input' => compact('windowRef')],
        ]);
    }
}
