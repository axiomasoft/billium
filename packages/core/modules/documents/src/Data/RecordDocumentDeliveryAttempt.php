<?php

declare(strict_types=1);

namespace Billium\Documents\Data;

use Packman\Attributes\Api;

#[Api(since: '1.0')]
final readonly class RecordDocumentDeliveryAttempt
{
    public function __construct(
        public DocumentScope $scope,
        public int $legalDocumentId,
        public string $attemptKey,
        public string $channel,
    ) {}
}
