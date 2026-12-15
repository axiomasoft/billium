<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Wire\SignedTransport;

final readonly class DocumentsClient
{
    public function __construct(private SignedTransport $transport) {}

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function issueInvoiceDocument(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'legal-document-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function issueClosingDocument(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'legal-document-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /**
     * @param array<string, mixed> $input
     * @return array<string, mixed>
     */
    public function issueDocumentCreditNote(string $sellerRef, int $authorityEpoch, string $commandKey, string $causationRef, array $input): array
    {
        return $this->transport->command(
            'legal-document-commands', $sellerRef, $authorityEpoch, $commandKey, $causationRef, __FUNCTION__, $input,
        );
    }

    /** @return array<string, mixed> */
    public function readLegalDocument(string $sellerRef, int $authorityEpoch, string $legalDocumentRef): array
    {
        return $this->transport->request('legal-document-queries', $sellerRef, $authorityEpoch, [
            'query' => ['operation' => __FUNCTION__, 'input' => $legalDocumentRef],
        ]);
    }

    /**
     * @param array<string, mixed> $filters
     * @return array<string, mixed>
     */
    public function listLegalDocuments(string $sellerRef, int $authorityEpoch, string $accountRef, array $filters = [], int $afterSeq = 0, int $limit = 100): array
    {
        return $this->transport->request('legal-document-queries', $sellerRef, $authorityEpoch, [
            'query' => ['operation' => __FUNCTION__, 'input' => [
                'accountRef' => $accountRef, 'filters' => (object) $filters,
                'after_seq' => (string) $afterSeq, 'limit' => $limit,
            ]],
        ]);
    }
}
