<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class EventFeedClient
{
    public function __construct(private SignedTransport $transport) {}

    /** @return array<string, mixed> */
    public function pullDomainEvents(string $sellerRef, int $afterSeq, int $limit = 100, ?int $authorityEpoch = null): array
    {
        return $this->transport->request('events/pull', $sellerRef, $authorityEpoch, [
            'query' => __FUNCTION__, 'after_seq' => (string) $afterSeq, 'limit' => $limit,
        ]);
    }
}
