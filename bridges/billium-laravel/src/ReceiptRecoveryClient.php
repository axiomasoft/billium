<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class ReceiptRecoveryClient
{
    public function __construct(private SignedTransport $transport) {}

    public function findCommandReceipt(string $sellerRef, string $commandKey, ?int $authorityEpoch = null): ?array
    {
        $response = $this->transport->request('receipts/find-command', $sellerRef, $authorityEpoch, [
            'query' => __FUNCTION__, 'commandKey' => $commandKey,
        ]);

        return $response['receipt'];
    }

    public function listByCausation(string $sellerRef, string $causationRef, ?int $authorityEpoch = null): array
    {
        $response = $this->transport->request('receipts/find-command', $sellerRef, $authorityEpoch, [
            'query' => __FUNCTION__, 'causationRef' => $causationRef,
        ]);

        return $response['receipts'];
    }

    public function verifyLegacyReceipt(string $sellerRef, string $opaqueDigest, ?int $authorityEpoch = null): ?array
    {
        $response = $this->transport->request('receipts/find-command', $sellerRef, $authorityEpoch, [
            'query' => __FUNCTION__, 'opaqueDigest' => $opaqueDigest,
        ]);

        return $response['receipt'];
    }
}
