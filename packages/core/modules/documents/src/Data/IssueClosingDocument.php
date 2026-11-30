<?php

declare(strict_types=1);

namespace Billium\Documents\Data;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Documents\Enums\DocumentType;
use Packman\Attributes\Api;

/** The closing finalization uses the issued parent invoice's legal document reference as its economic reference. */
#[Api(since: '1.0')]
final readonly class IssueClosingDocument
{
    /** @param array<string, mixed> $displayMetadata */
    public function __construct(
        public string $commandKey,
        public DocumentScope $scope,
        public DocumentType $documentType,
        public string $linkedInvoiceRef,
        public int $documentRevision,
        public string $finalizationRef,
        public string $approvedSnapshotDigest,
        public string $seriesRef,
        public string $periodKey,
        public array $displayMetadata = [],
        public ?string $legalDocumentRef = null,
    ) {
        if (! $documentType->isClosing()) {
            throw new ProblemException(ProblemCode::ValidationInvalid, 'A closing document requires act or upd');
        }
    }
}
