<?php

declare(strict_types=1);

namespace Billium\Documents\Internal\Services;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Core\Configuration\BilliumOptions;
use Billium\Core\Contracts\Runtime\CallerContext;
use Billium\Core\Database\BilliumSchema;
use Billium\Documents\Contracts\TrackableDocumentDelivery;
use Billium\Documents\Data\DocumentDeliveryTransition;
use Billium\Documents\Data\RecordDocumentDeliveryAttempt;
use Billium\Documents\Enums\DocumentDeliveryStatus;
use Billium\Documents\Internal\Support\DocumentRls;
use Billium\Documents\Internal\Support\RowCast;
use Illuminate\Database\Connection;
use Illuminate\Database\DatabaseManager;
use Packman\Attributes\Internal;

#[Internal]
final readonly class DocumentDeliveryTracker implements TrackableDocumentDelivery
{
    public function __construct(
        private DatabaseManager $databases,
        private BilliumOptions $options,
        private CallerContext $callers,
    ) {}

    public function recordAttempt(RecordDocumentDeliveryAttempt $attempt): DocumentDeliveryStatus
    {
        $caller = $this->callers->current();
        RowCast::assertScope($caller, $attempt->scope);
        RowCast::bounded($attempt->attemptKey, 'attemptKey');
        RowCast::bounded($attempt->channel, 'channel');

        return DocumentRls::inScope($this->databases, $this->options->connection, $caller, static function (Connection $db) use ($attempt): DocumentDeliveryStatus {
            $key = ['seller_ref' => $attempt->scope->sellerRef, 'environment' => $attempt->scope->environment,
                'legal_document_id' => $attempt->legalDocumentId, 'attempt_key' => $attempt->attemptKey];
            $rows = $db->table(BilliumSchema::qualify('billium_document_delivery'));
            $now = now();
            $rows->insertOrIgnore([...$key, 'channel' => $attempt->channel, 'status' => DocumentDeliveryStatus::Queued->value,
                'created_at' => $now, 'updated_at' => $now]);
            $row = $rows->where($key)->firstOrFail();
            if ($row->channel !== $attempt->channel) {
                throw new ProblemException(ProblemCode::ValidationInvalid, 'Attempt key is already bound to another channel');
            }

            return DocumentDeliveryStatus::from(RowCast::str($row->status, 'status'));
        });
    }

    public function transition(DocumentDeliveryTransition $callback): DocumentDeliveryStatus
    {
        $caller = $this->callers->current();
        RowCast::assertScope($caller, $callback->scope);
        RowCast::bounded($callback->attemptKey, 'attemptKey');

        return DocumentRls::inScope($this->databases, $this->options->connection, $caller, static function (Connection $db) use ($callback): DocumentDeliveryStatus {
            $attempt = $db->table(BilliumSchema::qualify('billium_document_delivery'))
                ->where('seller_ref', $callback->scope->sellerRef)->where('environment', $callback->scope->environment)
                ->where('legal_document_id', $callback->legalDocumentId)->where('attempt_key', $callback->attemptKey);
            // A concurrent callback may win the version check. Re-evaluate against its committed status.
            for ($tries = 0; $tries < 10; $tries++) {
                $row = (clone $attempt)->first();
                if ($row === null) {
                    throw new ProblemException(ProblemCode::ReferenceUnknown, 'Unknown document delivery attempt');
                }
                $current = DocumentDeliveryStatus::from(RowCast::str($row->status, 'status'));
                if ($current->alreadyPassed($callback->status)) {
                    return $current;
                }
                if (! $current->canAdvanceTo($callback->status)
                    || ($callback->status === DocumentDeliveryStatus::Signed) !== ($callback->signedAt !== null)) {
                    throw new ProblemException(ProblemCode::ValidationInvalid, 'Invalid delivery transition');
                }
                if ($row->external_envelope_id !== null && $callback->externalEnvelopeId !== null && $row->external_envelope_id !== $callback->externalEnvelopeId) {
                    throw new ProblemException(ProblemCode::ValidationInvalid, 'Delivery envelope identity changed');
                }
                $updated = (clone $attempt)->where('version', $row->version)->update(['status' => $callback->status->value, 'version' => RowCast::integer($row->version, 'version') + 1,
                    'signed_at' => $callback->signedAt?->format('Y-m-d H:i:s.uP'), 'rejection_reason' => $callback->rejectionReason,
                    'external_envelope_id' => $callback->externalEnvelopeId ?? $row->external_envelope_id, 'updated_at' => now()]);

                if ($updated === 1) {
                    return $callback->status;
                }
            }

            throw new ProblemException(ProblemCode::IdempotencyInFlight, 'Document delivery transition could not converge under concurrent updates');
        });
    }
}
