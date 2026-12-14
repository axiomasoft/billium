<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class ExecutionTaskClient
{
    public function __construct(private SignedTransport $transport) {}

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function admitPaymentExecution(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'execution-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, 'dispatchPayment', $input,
        );
    }

    /** @return array<string, mixed> */
    public function paymentStatusLive(string $sellerRef, string $paymentRef, ?string $sourceAuthority = null, ?int $authorityEpoch = null): array
    {
        return $this->transport->request('queries', $sellerRef, $authorityEpoch, [
            'query' => 'paymentStatus', 'selector' => compact('paymentRef', 'sourceAuthority'),
        ]);
    }

    /**
     * @param list<string> $kinds
     * @return array<string, mixed>
     */
    public function leaseHostTasks(string $sellerRef, array $kinds, int $maxTasks, int $leaseTtlSeconds, ?int $authorityEpoch = null, ?string $commandKey = null, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'execution-commands', $sellerRef, $authorityEpoch, $commandKey ?? bin2hex(random_bytes(16)),
            $causationRef, __FUNCTION__, ['kinds' => $kinds, 'max' => $maxTasks, 'lease_ttl_sec' => $leaseTtlSeconds],
        );
    }

    /** @return array<string, mixed> */
    public function heartbeatHostTask(string $sellerRef, string $taskId, string $leaseToken, ?int $authorityEpoch = null, ?string $commandKey = null, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'execution-commands', $sellerRef, $authorityEpoch, $commandKey ?? bin2hex(random_bytes(16)),
            $causationRef, __FUNCTION__, ['task_id' => $taskId, 'lease_token' => $leaseToken],
        );
    }

    /**
     * @param array<string, mixed> $result
     * @return array<string, mixed>
     */
    public function completeHostTask(string $sellerRef, string $taskId, string $leaseToken, array $result, ?int $authorityEpoch = null, ?string $commandKey = null, ?string $causationRef = null): array
    {
        return $this->transport->command(
            'execution-commands', $sellerRef, $authorityEpoch, $commandKey ?? bin2hex(random_bytes(16)),
            $causationRef, __FUNCTION__, ['task_id' => $taskId, 'lease_token' => $leaseToken, 'result' => (object) $result],
        );
    }
}
