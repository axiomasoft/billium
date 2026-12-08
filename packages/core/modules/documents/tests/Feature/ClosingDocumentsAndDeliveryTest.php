<?php

declare(strict_types=1);

namespace Billium\Documents\Tests\Feature;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Tests\Documents\Support\DocumentsTestCase;
use Billium\Documents\Contracts\TrackableDocumentDelivery;
use Billium\Documents\Data\CreateDocumentDraft;
use Billium\Documents\Data\DocumentDeliveryTransition;
use Billium\Documents\Data\IssueClosingDocument;
use Billium\Documents\Data\RecordDocumentDeliveryAttempt;
use Billium\Documents\Data\RegisterDocumentProfile;
use Billium\Documents\Data\VoidLegalDocument;
use Billium\Documents\Enums\DiscountTaxOrder;
use Billium\Documents\Enums\DocumentDeliveryStatus as Status;
use Billium\Documents\Enums\DocumentType;
use Billium\Documents\Enums\TaxConvention;
use DateTimeImmutable;
use Illuminate\Database\QueryException;
use PHPUnit\Framework\Attributes\Group;

#[Group('pg')]
final class ClosingDocumentsAndDeliveryTest extends DocumentsTestCase
{
    public function test_closing_documents_have_independent_series_and_monotonic_delivery(): void
    {
        $profile = $this->registerCompleteProfile();
        $scope = $this->docScope();
        $this->profiles()->register(new RegisterDocumentProfile($scope, 'closing', 1, $profile->jurisdictionRef,
            [DocumentType::Act, DocumentType::UniversalTransfer], $profile->numberingPolicy, $profile->taxSnapshotSchema,
            $profile->correctionPolicy, $profile->requiredFields, $profile->retentionPolicyRef, $profile->sellerSnapshot));
        $this->registerSeries();
        $basis = $this->prepareFinalizedInvoiceBasis();
        self::assertNotNull($basis->approvedSnapshotDigest);
        $invoice = $this->issuer()->issueInvoiceDocument($this->issueCommand('issue-invoice', 'a', $basis->approvedSnapshotDigest));
        $parent = self::text($invoice->body['legalDocumentRef']);
        $ledgerRows = fn (): array => [$this->rows('billium_obligation'), $this->rows('billium_invoice'), $this->rows('billium_allocation_receipt')];
        $before = $ledgerRows();

        $this->bindArithmeticTaxPort();
        foreach ([DocumentType::Act, DocumentType::UniversalTransfer] as $type) {
            $series = strtoupper($type->value);
            $this->registerSeries(seriesRef: $series, type: $type);
            $ref = 'basis-'.$type->value;
            $this->finalizations()->createDraft(new CreateDocumentDraft($scope, $ref, $type, $parent,
                1, $basis->basisDigest, 'closing', 1, $basis->currency, $basis->currencyExponent,
                TaxConvention::Exclusive, 'half_up', DiscountTaxOrder::DiscountBeforeTax,
                $basis->lines, $basis->buyerSnapshot, $basis->termsSnapshot));
            $final = $this->finalizations()->finalizeWithTaxPort($scope, $ref)->finalization;
            self::assertNotNull($final->approvedSnapshotDigest);
            $command = new IssueClosingDocument('issue-'.$type->value, $scope, $type, $parent, 1, $ref, $final->approvedSnapshotDigest, $series, '2026');
            $receipt = $this->issuer()->issueClosingDocument($command);
            self::assertTrue($receipt->accepted, $receipt->detail);
            self::assertSame($series.'-2026-000001', $receipt->body['legalNumber']);
            $replay = $this->issuer()->issueClosingDocument($command);
            self::assertTrue($replay->replayed);
            self::assertSame($receipt->body, $replay->body);
            self::assertSame($invoice->body['id'], $this->owner()->table(BilliumSchema::qualify('billium_document_legal'))
                ->where('id', $receipt->body['id'])->where('linked_invoice_ref', $parent)->value('linked_invoice_document_id'));
            $this->assertDelivery(self::integer($receipt->body['id']));
            $this->issuer()->voidLegalDocument(new VoidLegalDocument('void-'.$series, $scope, self::text($receipt->body['legalDocumentRef']), 'replace'));
            self::assertSame('issued', $this->owner()->table(BilliumSchema::qualify('billium_document_legal'))->where('id', $invoice->body['id'])->value('status'));
        }
        self::assertSame($before, $ledgerRows());

        foreach ([$this->docScope('other'), $this->docScope(environment: 'live')] as $foreign) {
            try {
                $this->issuer()->issueClosingDocument(new IssueClosingDocument('foreign', $foreign, $type, $parent, 2, $ref, $final->approvedSnapshotDigest, $series, '2026'));
                self::fail('Foreign scope accepted');
            } catch (ProblemException $error) {
                self::assertSame(ProblemCode::AuthDenied, $error->problem);
            }
        }
        $this->issuer()->voidLegalDocument(new VoidLegalDocument('void-invoice', $scope, $parent, 'cancel'));
        try {
            $result = $this->issuer()->issueClosingDocument(new IssueClosingDocument('void-parent', $scope, $type, $parent, 2, $ref, $final->approvedSnapshotDigest, $series, '2026'));
            self::assertSame(ProblemCode::ReferenceUnknown, $result->problem);
        } catch (ProblemException $error) {
            self::assertSame(ProblemCode::ReferenceUnknown, $error->problem);
        }
    }

    private function assertDelivery(int $id): void
    {
        $scope = $this->docScope();
        $tracker = $this->application()->make(TrackableDocumentDelivery::class);
        $attempt = new RecordDocumentDeliveryAttempt($scope, $id, 'attempt', 'provider');
        self::assertSame(Status::Queued, $tracker->recordAttempt($attempt));
        self::assertSame(Status::Queued, $tracker->recordAttempt($attempt));
        $table = BilliumSchema::qualify('billium_document_delivery');
        self::assertSame('bigint', $this->owner()->scalar('SELECT pg_typeof(legal_document_id)::text FROM '.$table.' WHERE legal_document_id = ?', [$id]));
        foreach ([Status::Sent, Status::Delivered, Status::Signed, Status::Signed, Status::Sent] as $index => $status) {
            $callback = new DocumentDeliveryTransition($scope, $id, 'attempt', $status, 'envelope',
                $status === Status::Signed ? new DateTimeImmutable('2027-01-01Z') : null);
            self::assertSame($index >= 2 ? Status::Signed : $status, $tracker->transition($callback));
        }
        self::assertSame(4, $this->owner()->table($table)->where('legal_document_id', $id)->value('version'));
        foreach ([Status::Failed, Status::Rejected] as $terminal) {
            $key = $terminal->value;
            $tracker->recordAttempt(new RecordDocumentDeliveryAttempt($scope, $id, $key, 'provider'));
            $path = $terminal === Status::Failed ? [$terminal] : [Status::Sent, Status::Delivered, $terminal];
            foreach ($path as $step) {
                self::assertSame($step, $tracker->transition(new DocumentDeliveryTransition($scope, $id, $key, $step)));
            }
            self::assertSame($terminal, $tracker->transition(new DocumentDeliveryTransition($scope, $id, $key, Status::Sent)));
        }
        foreach ([['foreign', $scope->environment], [$scope->sellerRef, 'live']] as [$seller, $env]) {
            try {
                $this->owner()->table($table)->insert(['seller_ref' => $seller, 'environment' => $env, 'legal_document_id' => $id,
                    'attempt_key' => 'foreign', 'channel' => 'provider', 'status' => 'queued', 'created_at' => now(), 'updated_at' => now()]);
                self::fail('Foreign delivery scope accepted');
            } catch (QueryException $error) {
                self::assertSame('23503', $error->getCode());
            }
        }
    }
}
