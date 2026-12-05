<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Accounting;

use Billium\Contracts\Contracts\Codec;
use Billium\Contracts\Contracts\SpecRevision;
use Billium\Contracts\Data\Envelopes\AccountingFactV1;
use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Platform\Contracts\Accounting\AccountingMapper;
use Billium\Platform\Data\Accounting\AccountingFactEnvelope;
use Billium\Platform\Data\Accounting\AccountingMappingResult;
use Billium\Platform\Data\Accounting\AccountingSourceRecord;
use Billium\Platform\Data\Accounting\FinBridgeExportEnvelope;
use Billium\Platform\Data\Accounting\QuarantinedFactRecord;
use DateTimeZone;
use InvalidArgumentException;
use LogicException;
use Override;
use Packman\Attributes\Internal;
use stdClass;

/**
 * Deterministic platform-owned accounting fact mapper and FinBridge contract translator.
 *
 * Strictly separates:
 * - CashIn / CashOut from unique authenticated actual provider effects (never bounded refundedTotal or allocations);
 * - NoncashExposure keyed by complete discrepancy basis fingerprint (linked, never double-counted as cash);
 * - Receivable facts from bounded ledger projections (linked corrections via originalFactRef);
 * - NoncashAllocation facts kept separate from cash facts;
 * - Unknown/unsupported schemas preserved in quarantine rather than dropped.
 *
 * Unambiguous mapping from domain/export fields to `billium.accounting.fact.v1` wire envelopes:
 * - `factKind` (`AccountingFactKind`) <-> wire `factType`
 * - `money->minor` (`amountMinor`, `int64`) & `currency` <-> wire `money` (`{amount: money->amount(), currency}`, zero float/double)
 * - `snapshotDigest` / `exportDigest` is internal only and MUST NOT be copied directly to wire `digest`;
 *   wire `digest` MUST be recomputed via `Codec::digest()` (`sha256(Rfc8785Jcs(envelope \ {digest}))`),
 *   `sourceFactRef` MUST equal `sha256(Rfc8785Jcs({aggregateRef, environment, factType, installationRef, revision, sellerRef}))`,
 *   and `economicContentSha256` is computed independently over normalized economic fields (`money -> {currency, minorUnits}`,
 *   accounting dates `YYYY-MM-DD`, sorted `advancePaymentRefs` and `settledAdvanceRefs`, excluding `cursorSeq`, `digest`, `specRevision`, `occurredAt`).
 * - `settledAdvanceRefs` (line 5b) and `taxContext.vatRateCode` synchronize from fact metadata when present.
 */
#[Internal]
final readonly class AccountingFactMapper implements AccountingMapper
{
    /** @var list<string> */
    public const array DEFAULT_INPUT_SCHEMAS = [
        'billium.event.v1',
        'billium.event.v2',
        'accounting.source.v1',
    ];

    /** @var list<string> */
    private const array SUPPORTED_EXPORT_CONTRACTS = [
        FinBridgeExportEnvelope::SCHEMA_V1,
    ];

    /** @var list<string> */
    private const array FORBIDDEN_GL_KEYS = [
        'glAccount',
        'gl_account',
        'debitAccount',
        'debit_account',
        'creditAccount',
        'credit_account',
        'journalEntry',
        'journal_entry',
        'journalLines',
        'journal_lines',
        'chartOfAccounts',
        'chart_of_accounts',
        'ledgerAccount',
        'ledger_account',
    ];

    private Codec $codec;

    /** @var list<string> */
    private array $supportedInputSchemas;

    private ActualCashFactMapper $cashMapper;

    private NoncashExposureFactMapper $exposureMapper;

    private ReceivableFactMapper $receivableMapper;

    private AllocationFactMapper $allocationMapper;

    /**
     * @param  list<string>|null  $supportedInputSchemas
     */
    public function __construct(?Codec $codec = null, ?array $supportedInputSchemas = null)
    {
        $this->codec = $codec ?? new Codec;
        $schemas = $supportedInputSchemas ?? self::DEFAULT_INPUT_SCHEMAS;
        $normalized = [];
        foreach ($schemas as $schema) {
            if (trim($schema) === '' || strlen($schema) > 200 || str_contains($schema, "\0")) {
                throw new InvalidArgumentException('Supported accounting input schema must be a bounded nonempty string');
            }
            if (! in_array($schema, $normalized, true)) {
                $normalized[] = $schema;
            }
        }
        if ($normalized === []) {
            throw new InvalidArgumentException('AccountingFactMapper requires at least one supported input schema');
        }
        $this->supportedInputSchemas = $normalized;

        $support = new AccountingFactSupport($this->codec);
        $this->cashMapper = new ActualCashFactMapper($support);
        $this->exposureMapper = new NoncashExposureFactMapper($support);
        $this->receivableMapper = new ReceivableFactMapper($support);
        $this->allocationMapper = new AllocationFactMapper($support);
    }

    #[Override]
    public function supportedInputSchemas(): array
    {
        return $this->supportedInputSchemas;
    }

    #[Override]
    public function supportsInputSchema(string $schemaVersion): bool
    {
        return in_array($schemaVersion, $this->supportedInputSchemas, true);
    }

    #[Override]
    public function withAdditionalInputSchemas(array $schemas): self
    {
        return new self($this->codec, [...$this->supportedInputSchemas, ...$schemas]);
    }

    #[Override]
    public function map(AccountingSourceRecord $record): AccountingMappingResult
    {
        if (! $this->supportsInputSchema($record->schemaVersion)) {
            $quarantineDigest = $this->codec->digest([
                'schemaVersion' => $record->schemaVersion,
                'eventType' => $record->eventType,
                'installationRef' => $record->installationRef,
                'sellerRef' => $record->sellerRef,
                'environment' => $record->environment,
                'aggregateRef' => $record->aggregateRef,
                'aggregateRevision' => $record->aggregateRevision,
                'payload' => $record->payload,
            ]);

            return AccountingMappingResult::quarantined(new QuarantinedFactRecord(
                quarantineRef: 'quarantine:'.substr($quarantineDigest, 7, 32),
                schemaVersion: $record->schemaVersion,
                eventType: $record->eventType,
                reason: "unsupported_input_schema:{$record->schemaVersion}",
                sourceRecord: $record,
                quarantinedAt: $record->occurredAt,
            ));
        }

        return match ($record->eventType) {
            'payment.effect.outcome.v1',
            'payment.captured',
            'payment.captured.v1',
            'refund.succeeded',
            'refund.succeeded.v1' => $this->cashMapper->map($record),

            'exposure.over_refund',
            'exposure.over_refund.v1',
            'exposure.over_capture',
            'exposure.over_capture.v1',
            'exposure.discrepancy',
            'exposure.discrepancy.v1' => $this->exposureMapper->map($record),

            'invoice.issued',
            'invoice.issued.v1' => $this->receivableMapper->mapInvoiceIssued($record),

            'credit_note.issued',
            'credit_note.issued.v1' => $this->receivableMapper->mapCreditNoteIssued($record),

            'write_off.recorded',
            'write_off.recorded.v1',
            'invoice.uncollectible.v1' => $this->receivableMapper->mapWriteOffRecorded($record),

            'allocation.applied',
            'allocation.applied.v1',
            'allocation.reversed',
            'allocation.reversed.v1' => $this->allocationMapper->map($record),

            default => AccountingMappingResult::ignored("non_accounting_event_type:{$record->eventType}"),
        };
    }

    /**
     * Builds the internal `finbridge.fact.export.v1` export payload (`factKind`, `amountMinor`,
     * `amountDecimal`, `snapshotDigest`, `exportDigest`).
     *
     * To emit the `billium.accounting.fact.v1` wire envelope, use {@see toAccountingFactV1()},
     * which maps `factKind` -> `factType`, `money` -> `{amount, currency}`, recomputes
     * `sourceFactRef` and transport `digest` (never copying `snapshotDigest` directly),
     * and synchronizes `settledAdvanceRefs` / `vatRateCode`.
     */
    #[Override]
    public function toFinBridge(
        AccountingFactEnvelope $fact,
        string $contractVersion = FinBridgeExportEnvelope::SCHEMA_V1,
    ): FinBridgeExportEnvelope {
        if (! in_array($contractVersion, self::SUPPORTED_EXPORT_CONTRACTS, true)) {
            throw new ProblemException(
                ProblemCode::SchemaUnsupported,
                "Unsupported FinBridge export contract version '{$contractVersion}'",
            );
        }

        $attributes = self::stripForbiddenGlFields($fact->metadata);
        $attributes['economicEffectRef'] = $fact->economicEffectRef;

        $canonical = [
            'schemaVersion' => $contractVersion,
            'sourceFactRef' => $fact->sourceFactRef,
            'factKind' => $fact->factKind->value,
            'category' => $fact->category->value,
            'installationRef' => $fact->installationRef,
            'sellerRef' => $fact->sellerRef,
            'environment' => $fact->environment,
            'sourceLineage' => $fact->sourceLineage,
            'currency' => $fact->money->currency->code,
            'amountMinor' => $fact->money->minor,
            'amountDecimal' => $fact->money->amount(),
            'occurredAt' => AccountingFactSupport::utc($fact->occurredAt),
            'snapshotDigest' => $fact->snapshotDigest,
            'originalFactRef' => $fact->originalFactRef,
            'linkedCashFactRefs' => $fact->linkedCashFactRefs,
            'exceptional' => $fact->exceptional,
            'attributes' => $attributes,
        ];

        return new FinBridgeExportEnvelope(
            schemaVersion: $contractVersion,
            sourceFactRef: $fact->sourceFactRef,
            factKind: $fact->factKind,
            category: $fact->category,
            installationRef: $fact->installationRef,
            sellerRef: $fact->sellerRef,
            environment: $fact->environment,
            sourceLineage: $fact->sourceLineage,
            currency: $fact->money->currency->code,
            amountMinor: $fact->money->minor,
            amountDecimal: $fact->money->amount(),
            occurredAt: $fact->occurredAt,
            snapshotDigest: $fact->snapshotDigest,
            exportDigest: $this->codec->digest($canonical),
            originalFactRef: $fact->originalFactRef,
            linkedCashFactRefs: $fact->linkedCashFactRefs,
            exceptional: $fact->exceptional,
            attributes: $attributes,
        );
    }

    /**
     * Translates an internal `AccountingFactEnvelope` into a validated `billium.accounting.fact.v1`
     * wire envelope with recomputed `sourceFactRef` and transport `digest` (never copying `snapshotDigest`).
     *
     * @param  array{taxabilityClass: string, priceIncludesVat: bool, vatRateCode?: string|null}  $taxContext
     * @param  list<string>|null  $advancePaymentRefs
     * @param  list<array{docNo: string, docDate: string, vatRateCode: string, settledGrossMinor: string, sourceFactRef?: string}>|null  $settledAdvanceRefs
     * @param  array{startDate: string, endDate: string}|null  $servicePeriod
     */
    public function toAccountingFactV1(
        AccountingFactEnvelope $fact,
        string $cursorSeq,
        string $buyerPartyRef,
        string $economicDate,
        string $aggregateRef,
        array $taxContext,
        ?string $specRevision = null,
        ?string $billiumLegalDocId = null,
        ?string $contractRef = null,
        ?array $advancePaymentRefs = null,
        ?array $settledAdvanceRefs = null,
        int $revision = 1,
        ?string $settlementChannel = null,
        ?string $revenueRecognitionPolicy = null,
        ?array $servicePeriod = null,
    ): AccountingFactV1 {
        $attributes = self::stripForbiddenGlFields($fact->metadata);
        $factType = $fact->factKind->value;

        if ($settledAdvanceRefs === null && isset($attributes['settledAdvanceRefs']) && is_array($attributes['settledAdvanceRefs'])) {
            /** @var list<array{docNo: string, docDate: string, vatRateCode: string, settledGrossMinor: string, sourceFactRef?: string}> $metaSettled */
            $metaSettled = array_values($attributes['settledAdvanceRefs']);
            $settledAdvanceRefs = $metaSettled;
        }
        if (! array_key_exists('vatRateCode', $taxContext) && isset($attributes['vatRateCode']) && is_string($attributes['vatRateCode'])) {
            $taxContext['vatRateCode'] = $attributes['vatRateCode'];
        }

        $sourceFactRef = 'sha256:'.hash('sha256', $this->codec->canonicalize([
            'aggregateRef' => $aggregateRef,
            'environment' => $fact->environment,
            'factType' => $factType,
            'installationRef' => $fact->installationRef,
            'revision' => $revision,
            'sellerRef' => $fact->sellerRef,
        ]));

        $utc = $fact->occurredAt->setTimezone(new DateTimeZone('UTC'));
        $micros = $utc->format('u');
        $occurredAt = $micros === '000000'
            ? $utc->format('Y-m-d\TH:i:s\Z')
            : $utc->format('Y-m-d\TH:i:s.u\Z');

        $payload = [
            'schema' => AccountingFactV1::SCHEMA,
            'specRevision' => $specRevision ?? SpecRevision::CURRENT,
            'cursorSeq' => $cursorSeq,
            'sourceFactRef' => $sourceFactRef,
            'installationRef' => $fact->installationRef,
            'environment' => $fact->environment,
            'sellerRef' => $fact->sellerRef,
            'buyerPartyRef' => $buyerPartyRef,
            'billiumLegalDocId' => $billiumLegalDocId,
            'contractRef' => $contractRef,
            'factType' => $factType,
            'aggregateRef' => $aggregateRef,
            'originalFactRef' => $fact->originalFactRef,
            'advancePaymentRefs' => $advancePaymentRefs ?? [],
            'revision' => $revision,
            'economicDate' => $economicDate,
            'occurredAt' => $occurredAt,
            'money' => $fact->money->toWire(),
            'settlementChannel' => $settlementChannel,
            'revenueRecognitionPolicy' => $revenueRecognitionPolicy,
            'servicePeriod' => $servicePeriod,
            'taxContext' => $taxContext,
        ];
        if ($settledAdvanceRefs !== null) {
            $payload['settledAdvanceRefs'] = $settledAdvanceRefs;
        }
        $payload['digest'] = $this->codec->digest($payload);

        $decoded = $this->codec->decode($this->codec->canonicalize($payload));
        if (! $decoded instanceof AccountingFactV1) {
            throw new LogicException('Expected AccountingFactV1 after decoding billium.accounting.fact.v1');
        }

        return $decoded;
    }

    /**
     * Computes cursor-independent `economicContentSha256` over the normalized economic field whitelist
     * (`money` as `{currency, minorUnits}`, accounting dates `YYYY-MM-DD`, excluding `cursorSeq`,
     * `digest`, `specRevision`, `occurredAt`, and `taxContext.vatRateCode`).
     */
    public function computeEconomicContentSha256(AccountingFactV1 $fact): string
    {
        $advances = [];
        foreach ($fact->advancePaymentRefs ?? [] as $ref) {
            if (is_string($ref)) {
                $advances[] = $ref;
            }
        }
        usort($advances, fn (string $a, string $b): int => $this->compareUtf16Jcs($a, $b));

        $settled = [];
        foreach ($fact->settledAdvanceRefs ?? [] as $item) {
            $entry = $item instanceof stdClass ? get_object_vars($item) : (is_array($item) ? $item : []);
            $settled[] = [
                'docNo' => $entry['docNo'] ?? null,
                'docDate' => $entry['docDate'] ?? null,
                'settledGrossMinor' => $entry['settledGrossMinor'] ?? null,
                'sourceFactRef' => $entry['sourceFactRef'] ?? null,
            ];
        }
        usort($settled, fn (array $a, array $b): int => $this->compareUtf16Jcs($a, $b));

        $servicePeriod = $fact->servicePeriod instanceof stdClass
            ? [
                'startDate' => $fact->servicePeriod->startDate ?? null,
                'endDate' => $fact->servicePeriod->endDate ?? null,
            ]
            : null;

        $tax = get_object_vars($fact->taxContext);

        $projection = [
            'aggregateRef' => $fact->aggregateRef,
            'environment' => $fact->environment,
            'factType' => $fact->factType,
            'installationRef' => $fact->installationRef,
            'revision' => $fact->revision,
            'sellerRef' => $fact->sellerRef,
            'buyerPartyRef' => $fact->buyerPartyRef,
            'billiumLegalDocId' => $fact->billiumLegalDocId,
            'contractRef' => $fact->contractRef,
            'originalFactRef' => $fact->originalFactRef,
            'economicDate' => $fact->economicDate,
            'settlementChannel' => $fact->settlementChannel,
            'revenueRecognitionPolicy' => $fact->revenueRecognitionPolicy,
            'servicePeriod' => $servicePeriod,
            'money' => [
                'currency' => $fact->money->currency->code,
                'minorUnits' => (string) $fact->money->minor,
            ],
            'taxContext' => [
                'taxabilityClass' => $tax['taxabilityClass'] ?? null,
                'priceIncludesVat' => $tax['priceIncludesVat'] ?? null,
            ],
            'advancePaymentRefs' => $advances,
            'settledAdvanceRefs' => $settled,
        ];

        return 'sha256:'.hash('sha256', $this->codec->canonicalize($projection));
    }

    private function compareUtf16Jcs(mixed $a, mixed $b): int
    {
        $aUtf16 = mb_convert_encoding($this->codec->canonicalize($a), 'UTF-16BE', 'UTF-8');
        $bUtf16 = mb_convert_encoding($this->codec->canonicalize($b), 'UTF-16BE', 'UTF-8');

        return strcmp($aUtf16, $bUtf16);
    }

    /**
     * Ensures no GL account or journal entry fields leak into FinBridge fact export payloads.
     *
     * @param  array<string, mixed>  $metadata
     * @return array<string, mixed>
     */
    private static function stripForbiddenGlFields(array $metadata): array
    {
        $clean = [];
        foreach ($metadata as $key => $value) {
            if (in_array($key, self::FORBIDDEN_GL_KEYS, true)) {
                continue;
            }
            $clean[$key] = $value;
        }

        return $clean;
    }
}
