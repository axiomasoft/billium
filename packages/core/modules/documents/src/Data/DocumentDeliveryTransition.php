<?php

declare(strict_types=1);

namespace Billium\Documents\Data;

use Billium\Documents\Enums\DocumentDeliveryStatus;
use DateTimeImmutable;
use Packman\Attributes\Api;

#[Api(since: '1.0')]
final readonly class DocumentDeliveryTransition
{
    public function __construct(
        public DocumentScope $scope,
        public int $legalDocumentId,
        public string $attemptKey,
        public DocumentDeliveryStatus $status,
        public ?string $externalEnvelopeId = null,
        public ?DateTimeImmutable $signedAt = null,
        public ?string $rejectionReason = null,
    ) {}
}
