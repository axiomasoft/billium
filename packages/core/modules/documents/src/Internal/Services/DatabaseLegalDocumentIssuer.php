<?php

declare(strict_types=1);

namespace Billium\Documents\Internal\Services;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Core\Contracts\Runner\OperationRunner;
use Billium\Core\Contracts\Runner\TransactionContext;
use Billium\Core\Contracts\Runtime\CallerContext;
use Billium\Core\Data\Runner\LockRequest;
use Billium\Core\Data\Runner\OperationSpec;
use Billium\Core\Data\Runner\StoredOutcome;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Enums\Modules\ModuleOperationClass;
use Billium\Core\Enums\Runner\LockRank;
use Billium\Core\Enums\Runtime\FinancialMode;
use Billium\Documents\Contracts\DocumentProfileRegistry;
use Billium\Documents\Contracts\DocumentsNumberingParticipant;
use Billium\Documents\Contracts\LedgerIssuePolicy;
use Billium\Documents\Contracts\LegalDocumentIssuer;
use Billium\Documents\Data\AllocateLegalNumberCommand;
use Billium\Documents\Data\DocumentScope;
use Billium\Documents\Data\IssueClosingDocument;
use Billium\Documents\Data\IssueLegalDocument;
use Billium\Documents\Data\LegalDocumentView;
use Billium\Documents\Data\UpdateLegalDocumentDisplayMetadata;
use Billium\Documents\Data\VoidLegalDocument;
use Billium\Documents\Enums\DocumentType;
use Billium\Documents\Enums\FinalizationState;
use Billium\Documents\Enums\LegalDocumentStatus;
use Billium\Documents\Internal\Canonical\CanonicalJson;
use Billium\Documents\Internal\DocumentReceipt;
use Billium\Documents\Internal\Reducers\DocumentSnapshotAssembler;
use Billium\Documents\Internal\Reducers\LegalIssuePreconditionChecker;
use Billium\Documents\Internal\Support\RowCast;
use Billium\Ledger\Contracts\LockedInvoiceSnapshotParticipant;
use Billium\Ledger\Data\Invoices\IssueInvoice;
use DateTimeImmutable;
use DateTimeZone;
use Illuminate\Database\DatabaseManager;
use LogicException;
use Packman\Attributes\Internal;
use stdClass;

#[Internal]
final readonly class DatabaseLegalDocumentIssuer implements LegalDocumentIssuer
{
    public function __construct(
        private DatabaseManager $databases,
        private OperationRunner $runner,
        private CallerContext $callers,
        private DocumentProfileRegistry $profiles,
        private LedgerIssuePolicy $ledgerIssuePolicy,
        private LockedInvoiceSnapshotParticipant $lockedInvoiceSnapshots,
        private DocumentsNumberingParticipant $numberingParticipant,
        private LegalIssuePreconditionChecker $preconditions = new LegalIssuePreconditionChecker,
        private DocumentSnapshotAssembler $assembler = new DocumentSnapshotAssembler,
    ) {}

    public function issueInvoiceDocument(IssueLegalDocument $command): StoredOutcome
    {
        return $this->issue($command, DocumentType::Invoice, $command->economicRef);
    }

    public function issueClosingDocument(IssueClosingDocument $command): StoredOutcome
    {
        return $this->issue($command, $command->documentType, $command->linkedInvoiceRef);
    }

    private function issue(IssueLegalDocument|IssueClosingDocument $command, DocumentType $type, string $economicRef): StoredOutcome
    {
        $caller = $this->callers->current();
        RowCast::assertScope($caller, $command->scope);
        RowCast::bounded($command->commandKey, 'commandKey');
        if ($command instanceof IssueLegalDocument) {
            RowCast::bounded($command->invoiceRef, 'invoiceRef');
        }
        RowCast::bounded($economicRef, 'economicRef');
        RowCast::bounded($command->finalizationRef, 'finalizationRef');
        RowCast::bounded($command->approvedSnapshotDigest, 'approvedSnapshotDigest');
        RowCast::bounded($command->seriesRef, 'seriesRef');
        RowCast::bounded($command->periodKey, 'periodKey', 32);
        if ($command->documentRevision < 1) {
            throw new ProblemException(ProblemCode::ValidationInvalid, 'documentRevision must be positive');
        }
        $this->preconditions->assertDisplayMetadataAllowList($command->displayMetadata);

        $legalDocumentRef = $command->legalDocumentRef !== null
            ? RowCast::bounded($command->legalDocumentRef, 'legalDocumentRef')
            : $this->preconditions->deterministicLegalDocumentRef($caller->sellerRef, $caller->environment, $type, $economicRef, $command->documentRevision);

        $digest = $command instanceof IssueLegalDocument
            ? $this->preconditions->computeIssueDigest($command, $legalDocumentRef)
            : CanonicalJson::digest([
                $caller->sellerRef, $caller->environment, $type->value, $economicRef, $command->documentRevision,
                $command->finalizationRef, $command->approvedSnapshotDigest, $command->seriesRef, $command->periodKey,
                $command->displayMetadata, $legalDocumentRef,
            ]);

        return $this->runner->run(
            spec: new OperationSpec(
                commandKind: $type->isClosing() ? 'documents.closing_document.issue.v1' : 'documents.legal_document.issue.v1',
                sellerRef: $caller->sellerRef,
                environment: $caller->environment,
                mode: $type->isClosing() ? FinancialMode::Administrative : FinancialMode::Active,
                operationClass: ModuleOperationClass::NewIntent,
                modules: ['platform', 'ledger', 'documents'],
                commandKey: $command->commandKey,
                digest: $digest,
                commitKind: $type->isClosing() ? null : 'documents.legal_document.issued',
            ),
            body: function (TransactionContext $context) use ($caller, $command, $legalDocumentRef, $type, $economicRef): DocumentReceipt {
                $this->runner->assertCurrent($context, 'documents');
                $db = $this->databases->connection($context->connectionName());

                $finRow = $db->table(BilliumSchema::qualify('billium_document_finalization'))
                    ->where('seller_ref', $caller->sellerRef)
                    ->where('environment', $caller->environment)
                    ->where('finalization_ref', $command->finalizationRef)
                    ->where('state', '<>', FinalizationState::Superseded->value)
                    ->first();

                if ($finRow === null) {
                    throw new ProblemException(ProblemCode::ValidationInvalid, 'billium.documents.snapshot_not_ready');
                }

                $finalization = $this->preconditions->assertFinalizationReadyForIssue(
                    finalization: DatabaseDocumentFinalizationService::hydrate($finRow),
                    expectedType: $type,
                    expectedEconomicRef: $economicRef,
                    expectedApprovedSnapshotDigest: $command->approvedSnapshotDigest,
                );
                $profile = $this->profiles->requireComplete(
                    new DocumentScope($caller->sellerRef, $caller->environment),
                    RowCast::str($finRow->profile_ref, 'profile_ref'),
                    $finalization->profileVersion,
                    $type,
                );
                $this->preconditions->assertRequiredBuyerFields($profile, $finalization->buyerSnapshot);

                $series = $db->table(BilliumSchema::qualify('billium_document_series'))
                    ->where('seller_ref', $caller->sellerRef)
                    ->where('environment', $caller->environment)
                    ->where('series_ref', $command->seriesRef)
                    ->where('period_key', $command->periodKey)
                    ->first();

                if ($series === null) {
                    throw new ProblemException(ProblemCode::AuthDenied, 'billium.documents.series_not_in_scope');
                }
                $this->preconditions->assertSeriesEligible(
                    active: RowCast::boolean($series->active, 'active'),
                    seriesType: DocumentType::from(RowCast::str($series->document_type, 'document_type')),
                    expectedType: $type,
                );

                $seriesId = RowCast::integer($series->id, 'id');

                if ($command instanceof IssueLegalDocument) {
                    $ledgerReceipt = $this->ledgerIssuePolicy->issue(
                        $context,
                        new IssueInvoice($command->commandKey, $command->scope, $command->invoiceRef),
                        $legalDocumentRef,
                    );
                    $lockedInvoice = $this->lockedInvoiceSnapshots->lockedInvoiceSnapshot($context, $command->scope, $command->invoiceRef);

                    $this->preconditions->assertLockedInvoiceMatchesFinalization($lockedInvoice, $ledgerReceipt->body(), $finalization, $legalDocumentRef);
                } else {
                    // Serialize closing issues with each other and with voiding the parent invoice.
                    $context->lock(new LockRequest(LockRank::LegalDocument, 'billium_document_legal',
                        [$command->linkedInvoiceRef], keyColumn: 'legal_document_ref'));
                    $invoice = $db->table(BilliumSchema::qualify('billium_document_legal'))
                        ->where('seller_ref', $caller->sellerRef)
                        ->where('environment', $caller->environment)
                        ->where('document_type', DocumentType::Invoice->value)
                        ->where('legal_document_ref', $command->linkedInvoiceRef)
                        ->where('status', LegalDocumentStatus::Issued->value)
                        ->first();
                    if ($invoice === null) {
                        throw new ProblemException(ProblemCode::ReferenceUnknown, 'billium.documents.issued_invoice_required');
                    }
                }

                // Step 3: if another concurrent worker already committed this exact legal basis, replay cleanly without touching series.
                $existingLegal = $db->table(BilliumSchema::qualify('billium_document_legal'))
                    ->where('seller_ref', $caller->sellerRef)
                    ->where('environment', $caller->environment)
                    ->where('document_type', $type->value)
                    ->where('economic_ref', $economicRef)
                    ->where('document_revision', $command->documentRevision)
                    ->first();

                if ($existingLegal !== null) {
                    $existingView = self::hydrate($existingLegal);
                    $this->preconditions->assertExistingLegalMatchesOrThrow(
                        existing: $existingView,
                        approvedSnapshotDigest: $command->approvedSnapshotDigest,
                        seriesRef: $command->seriesRef,
                        periodKey: $command->periodKey,
                        legalDocumentRef: $legalDocumentRef,
                    );

                    return new DocumentReceipt(
                        'documents.legal_document.issued',
                        $this->preconditions->viewToReceiptBody($existingView),
                    );
                }

                // Step 4: lock DocumentSeries (130), increment next_number, insert legal doc + number journal.
                $roundingMode = RowCast::str($finRow->rounding_mode, 'rounding_mode');
                $roundingPolicyVersion = $roundingMode.'/1';
                $termsRoundingPolicy = $finalization->termsSnapshot['roundingPolicyVersion'] ?? null;
                $defaultLineRoundingPolicy = is_string($termsRoundingPolicy) && trim($termsRoundingPolicy) !== ''
                    ? $termsRoundingPolicy
                    : $roundingPolicyVersion;

                $linesSnapshot = $this->assembler->serializeFinalizationLines($finalization, $defaultLineRoundingPolicy);
                $taxSnapshotPayload = $finalization->taxSnapshot !== null
                    ? [
                        ...$this->assembler->serializeTaxSnapshot($finalization->taxSnapshot),
                        'roundingPolicyVersion' => $roundingPolicyVersion,
                    ]
                    : throw new LogicException('Snapshot-ready finalization missing tax snapshot payload');

                $view = $this->numberingParticipant->allocateAndRecord($context, new AllocateLegalNumberCommand(
                    legalDocumentRef: $legalDocumentRef,
                    documentType: $type,
                    economicRef: $economicRef,
                    documentRevision: $command->documentRevision,
                    seriesId: $seriesId,
                    profileId: $profile->id,
                    profileVersion: $profile->version,
                    finalizationId: $finalization->id,
                    basisRevision: $finalization->basisRevision,
                    basisDigest: $finalization->basisDigest,
                    approvedSnapshotDigest: $command->approvedSnapshotDigest,
                    currency: $finalization->currency,
                    subtotalMinor: $finalization->subtotalMinor ?? throw new LogicException('Missing subtotalMinor'),
                    taxMinor: $finalization->taxMinor ?? throw new LogicException('Missing taxMinor'),
                    totalMinor: $finalization->totalMinor ?? throw new LogicException('Missing totalMinor'),
                    sellerSnapshot: $profile->sellerSnapshot,
                    buyerSnapshot: $finalization->buyerSnapshot,
                    taxSnapshot: $taxSnapshotPayload,
                    termsSnapshot: $finalization->termsSnapshot,
                    linesSnapshot: $linesSnapshot,
                    displayMetadata: $command->displayMetadata,
                    receiptRef: 'legal-issue:'.$legalDocumentRef,
                ));

                return new DocumentReceipt('documents.legal_document.issued', $this->preconditions->viewToReceiptBody($view));
            },
        );
    }

    public function voidLegalDocument(VoidLegalDocument $command): StoredOutcome
    {
        $caller = $this->callers->current();
        RowCast::assertScope($caller, $command->scope);
        RowCast::bounded($command->commandKey, 'commandKey');
        RowCast::bounded($command->legalDocumentRef, 'legalDocumentRef');
        RowCast::bounded($command->reason, 'reason', 500);

        $digest = $this->preconditions->computeVoidDigest($caller->sellerRef, $caller->environment, $command);

        return $this->runner->run(
            spec: new OperationSpec(
                commandKind: 'documents.legal_document.void.v1',
                sellerRef: $caller->sellerRef,
                environment: $caller->environment,
                mode: FinancialMode::Administrative,
                operationClass: ModuleOperationClass::NewIntent,
                modules: ['platform', 'ledger', 'documents'],
                commandKey: $command->commandKey,
                digest: $digest,
            ),
            body: function (TransactionContext $context) use ($caller, $command): DocumentReceipt {
                $this->runner->assertCurrent($context, 'documents');
                $db = $this->databases->connection($context->connectionName());
                $now = new DateTimeImmutable('now', new DateTimeZone('UTC'))->format('Y-m-d\TH:i:s.u\Z');

                $row = $db->table(BilliumSchema::qualify('billium_document_legal'))
                    ->where('seller_ref', $caller->sellerRef)
                    ->where('environment', $caller->environment)
                    ->where('legal_document_ref', $command->legalDocumentRef)
                    ->first();

                if ($row === null) {
                    throw new ProblemException(ProblemCode::ReferenceUnknown, 'billium.documents.legal_document_not_found');
                }

                if (DocumentType::from(RowCast::str($row->document_type, 'document_type'))->isClosing()) {
                    $policy = $db->table(BilliumSchema::qualify('billium_document_profile'))->where('id', $row->profile_id)->value('correction_policy');
                    if ((RowCast::jsonObject($policy, 'correction_policy')['allowVoid'] ?? true) !== true) {
                        throw new ProblemException(ProblemCode::InvoiceTransitionInvalid, 'billium.documents.void_forbidden');
                    }
                }

                $status = LegalDocumentStatus::from(RowCast::str($row->status, 'status'));
                if (! $this->preconditions->decideVoidTransition($status, RowCast::optStr($row->void_reason, 'void_reason'), $command->reason)) {
                    return new DocumentReceipt('documents.legal_document.voided', $this->preconditions->viewToReceiptBody(self::hydrate($row)));
                }

                $affected = $db->table(BilliumSchema::qualify('billium_document_legal'))
                    ->where('id', RowCast::integer($row->id, 'id'))
                    ->where('status', LegalDocumentStatus::Issued->value)
                    ->update([
                        'status' => LegalDocumentStatus::Voided->value,
                        'void_reason' => $command->reason,
                        'voided_at' => $now,
                    ]);

                if ($affected === 0) {
                    throw new ProblemException(ProblemCode::InvoiceTransitionInvalid, 'billium.documents.void_transition_conflict');
                }

                $db->table(BilliumSchema::qualify('billium_document_number_journal'))->insert([
                    'seller_ref' => $caller->sellerRef,
                    'environment' => $caller->environment,
                    'series_ref' => RowCast::str($row->series_ref, 'series_ref'),
                    'period_key' => RowCast::str($row->period_key, 'period_key'),
                    'sequence_number' => RowCast::integer($row->sequence_number, 'sequence_number'),
                    'legal_number' => RowCast::str($row->legal_number, 'legal_number'),
                    'legal_document_ref' => RowCast::str($row->legal_document_ref, 'legal_document_ref'),
                    'event_kind' => 'voided',
                    'reason' => $command->reason,
                    'occurred_at' => $now,
                ]);

                $updated = $db->table(BilliumSchema::qualify('billium_document_legal'))->where('id', RowCast::integer($row->id, 'id'))->first();
                if ($updated === null) {
                    throw new LogicException('Voided legal document disappeared');
                }

                return new DocumentReceipt('documents.legal_document.voided', $this->preconditions->viewToReceiptBody(self::hydrate($updated)));
            },
        );
    }

    public function updateDisplayMetadata(UpdateLegalDocumentDisplayMetadata $command): StoredOutcome
    {
        $caller = $this->callers->current();
        RowCast::assertScope($caller, $command->scope);
        RowCast::bounded($command->commandKey, 'commandKey');
        RowCast::bounded($command->legalDocumentRef, 'legalDocumentRef');
        $this->preconditions->assertDisplayMetadataAllowList($command->displayMetadata);

        $digest = $this->preconditions->computeDisplayMetadataDigest($caller->sellerRef, $caller->environment, $command);

        return $this->runner->run(
            spec: new OperationSpec(
                commandKind: 'documents.legal_document.display_metadata.v1',
                sellerRef: $caller->sellerRef,
                environment: $caller->environment,
                mode: FinancialMode::Administrative,
                operationClass: ModuleOperationClass::NewIntent,
                modules: ['platform', 'ledger', 'documents'],
                commandKey: $command->commandKey,
                digest: $digest,
            ),
            body: function (TransactionContext $context) use ($caller, $command): DocumentReceipt {
                $this->runner->assertCurrent($context, 'documents');
                $db = $this->databases->connection($context->connectionName());

                $row = $db->table(BilliumSchema::qualify('billium_document_legal'))
                    ->where('seller_ref', $caller->sellerRef)
                    ->where('environment', $caller->environment)
                    ->where('legal_document_ref', $command->legalDocumentRef)
                    ->first();

                if ($row === null) {
                    throw new ProblemException(ProblemCode::ReferenceUnknown, 'billium.documents.legal_document_not_found');
                }

                $merged = $this->preconditions->mergeDisplayMetadata(
                    RowCast::jsonObject($row->display_metadata, 'display_metadata'),
                    $command->displayMetadata,
                );

                $db->table(BilliumSchema::qualify('billium_document_legal'))
                    ->where('id', RowCast::integer($row->id, 'id'))
                    ->update(['display_metadata' => CanonicalJson::encodeObject($merged)]);

                $updated = $db->table(BilliumSchema::qualify('billium_document_legal'))->where('id', RowCast::integer($row->id, 'id'))->first();
                if ($updated === null) {
                    throw new LogicException('Updated legal document disappeared');
                }

                return new DocumentReceipt('documents.legal_document.display_metadata_updated', $this->preconditions->viewToReceiptBody(self::hydrate($updated)));
            },
        );
    }

    public static function hydrate(stdClass $row): LegalDocumentView
    {
        $rawLines = RowCast::jsonList($row->lines_snapshot, 'lines_snapshot');
        $linesSnapshot = [];
        foreach ($rawLines as $item) {
            if (! is_array($item)) {
                throw new LogicException('Expected JSON object element in lines_snapshot');
            }
            /** @var array<string, mixed> $typed */
            $typed = $item;
            $linesSnapshot[] = $typed;
        }

        return new LegalDocumentView(
            id: RowCast::integer($row->id, 'id'),
            legalDocumentRef: RowCast::str($row->legal_document_ref, 'legal_document_ref'),
            sellerRef: RowCast::str($row->seller_ref, 'seller_ref'),
            environment: RowCast::str($row->environment, 'environment'),
            documentType: DocumentType::from(RowCast::str($row->document_type, 'document_type')),
            economicRef: RowCast::str($row->economic_ref, 'economic_ref'),
            documentRevision: RowCast::integer($row->document_revision, 'document_revision'),
            seriesRef: RowCast::str($row->series_ref, 'series_ref'),
            periodKey: RowCast::str($row->period_key, 'period_key'),
            sequenceNumber: RowCast::integer($row->sequence_number, 'sequence_number'),
            legalNumber: RowCast::str($row->legal_number, 'legal_number'),
            status: LegalDocumentStatus::from(RowCast::str($row->status, 'status')),
            profileVersion: RowCast::integer($row->profile_version, 'profile_version'),
            finalizationId: RowCast::integer($row->finalization_id, 'finalization_id'),
            basisRevision: RowCast::integer($row->basis_revision, 'basis_revision'),
            basisDigest: RowCast::str($row->basis_digest, 'basis_digest'),
            approvedSnapshotDigest: RowCast::str($row->approved_snapshot_digest, 'approved_snapshot_digest'),
            currency: RowCast::str($row->currency, 'currency'),
            subtotalMinor: RowCast::integer($row->subtotal_minor, 'subtotal_minor'),
            taxMinor: RowCast::integer($row->tax_minor, 'tax_minor'),
            totalMinor: RowCast::integer($row->total_minor, 'total_minor'),
            sellerSnapshot: RowCast::jsonObject($row->seller_snapshot, 'seller_snapshot'),
            buyerSnapshot: RowCast::jsonObject($row->buyer_snapshot, 'buyer_snapshot'),
            taxSnapshot: RowCast::jsonObject($row->tax_snapshot, 'tax_snapshot'),
            termsSnapshot: RowCast::jsonObject($row->terms_snapshot, 'terms_snapshot'),
            linesSnapshot: $linesSnapshot,
            displayMetadata: RowCast::jsonObject($row->display_metadata, 'display_metadata'),
            originalLegalDocumentRef: RowCast::optStr($row->original_legal_document_ref, 'original_legal_document_ref'),
            voidReason: RowCast::optStr($row->void_reason, 'void_reason'),
            voidedAt: RowCast::optTimestamp($row->voided_at, 'voided_at'),
            receiptRef: RowCast::str($row->receipt_ref, 'receipt_ref'),
            issuedAt: RowCast::timestamp($row->issued_at, 'issued_at'),
        );
    }
}
