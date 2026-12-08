<?php

declare(strict_types=1);

namespace Billium\Platform\Internal\Inbox;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Core\Contracts\Runner\OperationRunner;
use Billium\Core\Contracts\Runner\TransactionContext;
use Billium\Core\Contracts\Runtime\AuthenticatedObservationContext;
use Billium\Core\Contracts\Runtime\CallerContext;
use Billium\Core\Data\Runtime\Caller;
use Billium\Core\Data\Runtime\FinancialScope;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Database\RlsSessionContext;
use Billium\Core\Exceptions\Runner\LockPlanChanged;
use Billium\Platform\Contracts\Inbox\CustodyHandler;
use Billium\Platform\Data\Inbox\CustodyDisposition;
use Billium\Platform\Data\Inbox\CustodyResult;
use Billium\Platform\Data\Inbox\HandlerOutcome;
use Billium\Platform\Data\Inbox\HandlerOutcomeKind;
use Billium\Platform\Internal\Feed\ObservationCommandHistory;
use Billium\Platform\Internal\Feed\ObservationScopes;
use Billium\Platform\Internal\Feed\PartitionRow;
use Billium\Platform\Internal\Feed\PartitionStore;
use Billium\Platform\Internal\Installation\Rows;
use Billium\Platform\Internal\Reducers\CustodyRoutingReducer;
use Closure;
use Illuminate\Database\Connection;
use LogicException;
use Packman\Attributes\Internal;
use stdClass;

/**
 * Source-scoped observation custody inside the caller's open root Tx (13/23).
 *
 * Order of one root: partition lock (rank 30) → immutable delivery claim → frontier decision → at most ONE handler call
 * (economic apply) for the delivery that is next in order. Further sequences are drained by new roots; no handler loop
 * ever discovers lower-rank locks after funds. The custody frontier advances over contiguous durable arrivals; the
 * accounting frontier advances over durable dispositions in source order, a dependency-parked one included, so a parked
 * observation never blocks its partition.
 */
#[Internal]
final readonly class CustodyProcessor
{
    /**
     * @param  Closure(): OperationRunner  $runner
     * @param  Closure(): CallerContext  $callers
     */
    public function __construct(
        private PartitionStore $partitions,
        private Closure $runner,
        private Closure $callers,
        private int $retryBackoffSeconds = 5,
        private int $retryBudget = 10,
        private ?AuthenticatedObservationContext $origins = null,
        private CustodyRoutingReducer $reducer = new CustodyRoutingReducer,
    ) {}

    public function sourceForPartition(Caller $caller, string $channel, int $partitionId): string
    {
        return Rows::string($this->scopeForPartition($caller, $channel, $partitionId)->sourceAuthority);
    }

    public function sourceForInbox(Caller $caller, string $channel, int $inboxId): string
    {
        return Rows::string($this->scopeForInbox($caller, $channel, $inboxId)->sourceAuthority);
    }

    public function scopeForPartition(Caller $caller, string $channel, int $partitionId): FinancialScope
    {
        return $this->plannedScope('billium_feed_partition', 'partition_id', $caller, $channel, $partitionId);
    }

    public function scopeForInbox(Caller $caller, string $channel, int $inboxId): FinancialScope
    {
        return $this->plannedScope('billium_inbox_message', 'inbox_id', $caller, $channel, $inboxId);
    }

    private function plannedScope(string $table, string $target, Caller $caller, string $channel, int $id): FinancialScope
    {
        $authenticated = ($this->callers)()->current();
        if (get_object_vars($authenticated) !== get_object_vars($caller)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'The planning scope differs from the authenticated caller');
        }
        $db = $this->partitions->defaultConnection();
        $read = static function () use ($db, $table, $target, $authenticated, $channel, $id): array {
            $source = $db->table(BilliumSchema::qualify($table))
                ->where('seller_ref', $authenticated->sellerRef)->where('environment', $authenticated->environment)
                ->where('channel', $channel)->where('id', $id)->value('source_authority');

            return [$source, is_string($source) ? ObservationScopes::binding($db, $target, $id) : null];
        };
        [$source, $binding] = $db->transactionLevel() > 0
            ? (static function () use ($db, $authenticated, $read): array {
                RlsSessionContext::apply($db, $authenticated);

                return $read();
            })()
            : $db->transaction(static function () use ($db, $authenticated, $read): array {
                RlsSessionContext::apply($db, $authenticated);

                return $read();
            });
        if (! is_string($source)) {
            throw new ProblemException(ProblemCode::ReferenceUnknown, 'Unknown source-scoped reference');
        }
        if (! in_array($source, $authenticated->sourceAuthorities, true)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'The reference is outside the authenticated source scope');
        }

        return ObservationScopes::selection($caller, $source, $binding);
    }

    private function assertSelectedSource(TransactionContext $context, string $source): void
    {
        if (! $context->spec()->selectsSource($source)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'The observation differs from the selected financial source');
        }
    }

    public function enqueueCustody(TransactionContext $context, string $channel, stdClass $envelope, CustodyHandler $handler): CustodyResult
    {
        return $this->process($context, $channel, $envelope, $handler, custodyOnly: true);
    }

    public function process(TransactionContext $context, string $channel, stdClass $envelope, CustodyHandler $handler, ?string $rootOperationRef = null, ?string $proofDigest = null, bool $custodyOnly = false): CustodyResult
    {
        ($this->runner)()->assertCurrent($context, 'platform');
        $e = InboxEnvelope::from($channel, $envelope);
        $e->authorize($context->caller());
        $this->assertSelectedSource($context, $e->sourceAuthority);
        $db = $this->partitions->connection($context);

        if ($proofDigest === null && $context->spec()->financialScope?->intentOwnerNamespace !== null) {
            throw new ProblemException(ProblemCode::AuthDenied, 'Qualified custody requires authenticated original provenance');
        }
        $account = $envelope->providerAccountRef ?? null;
        $rootRef = $envelope->originalPaymentRef ?? $e->operationRef;
        if ($proofDigest !== null && ($channel !== 'payment.observation' || $rootOperationRef !== $rootRef || ! is_string($account) || $account === '')) {
            throw new ProblemException(ProblemCode::AuthDenied, 'Observation differs from authenticated root');
        }
        $command = null;
        $selection = $context->spec()->financialScope;
        if ($proofDigest !== null) {
            if ($selection === null || $this->origins === null) {
                throw new ProblemException(ProblemCode::AuthDenied, 'No authenticated custody context');
            }
            $command = $this->origins->assertOrigin($context->caller(), $selection, $envelope, $proofDigest);
            if (ObservationCommandHistory::conflicts($db, $selection, $command, $envelope, $proofDigest)) {
                return new CustodyResult(CustodyDisposition::Conflict, status: 'quarantined');
            }
        }
        $root = is_string($account) && is_string($rootRef) ? ObservationScopes::claim($db, $context, $channel, $e->sourceAuthority, $account,
            $rootRef, $e->sourceLineage, $e->partitionRef, $proofDigest) : null;
        if ($root !== null && $command !== null) {
            ObservationCommandHistory::store($db, $selection, $command, $envelope, $proofDigest, Rows::int($root->id));
        }
        $active = $root === null ? null : ObservationScopes::live($db, Rows::int($root->id));
        $changed = $root !== null && (($active->sourceLineage ?? $root->first_source_lineage) !== $e->sourceLineage
            || ($active->partitionRef ?? $root->first_partition_ref) !== $e->partitionRef);
        $partition = $this->partitions->live($db, $e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef);
        if ($partition === null && ($e->sourceSequence === 1 || $this->retiredNamespace($db, $e) || $this->bootstrapOpen($db, $e))) {
            // Bootstrap can admit a partition at any sequence, including in a fresh namespace.
            // Re-read under its admission lock while bootstrap is open or a retired partition exists.
            $this->partitions->lockNamespace($db, $e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef);
            $partition = $this->partitions->live($db, $e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef);
        }
        $heldCollision = false;
        if ($changed && $partition === null && $active !== null && ! $this->retiredNamespace($db, $e)) {
            $active = $this->partitions->lock($context, $active);
            $this->partitions->requireRecovery($db, $active, 'lineage_changed');
        }
        $created = false;
        if ($partition !== null) {
            $partition = $this->partitions->lock($context, $partition);
            $physicalRoot = ObservationScopes::binding($db, 'partition_id', $partition->id);
            if ($root !== null && $physicalRoot !== null && $root->id !== $physicalRoot->id) {
                // Keep the competing authenticated delivery without touching the original physical stream.
                $partition = null;
                $heldCollision = true;
            }
        } elseif (! $changed && ($root === null || ObservationScopes::openBootstrap($db, Rows::int($root->id)) === null) && $e->sourceSequence === 1 && ! $this->bootstrapOpen($db, $e) && ! $this->retiredNamespace($db, $e)) {
            // The first delivery of a namespace opens its partition (cursor 0); anything later waits for earlier sequences.
            $partition = $this->partitions->create($db, $e->channel, $e->sourceAuthority, $e->sourceLineage, $e->sellerRef, $e->environment, $e->partitionRef);
            $created = $partition !== null;
            if ($partition === null) {
                $live = $this->partitions->live($db, $e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef);
                $partition = $live === null ? throw new LockPlanChanged('Concurrent partition creation') : $this->partitions->lock($context, $live);
            }
        }
        $existing = $this->identity($db, $e);
        if ($existing !== null && $root !== null && Rows::field($existing, 'content_digest') === $e->contentDigest) {
            ObservationScopes::link($db, 'inbox_id', Rows::int(Rows::field($existing, 'id')), $root, $proofDigest);
        }
        if ($partition !== null) {
            $linked = ObservationScopes::binding($db, 'partition_id', $partition->id);
            if ($linked?->id !== $root?->id && ! $created) {
                if ($root === null || $linked !== null) {
                    throw new ProblemException(ProblemCode::ObservationConflict, 'Physical partition has a different original owner');
                }
                if ($existing === null || $partition->sourceLineage !== $e->sourceLineage || Rows::field($existing, 'content_digest') !== $e->contentDigest
                    || Rows::field($existing, 'partition_id') !== $partition->id) {
                    throw new ProblemException(ProblemCode::RecoveryRequired, 'Existing partition generation needs independent replay proof');
                }
                if ($db->selectOne('SELECT 1 FROM '.BilliumSchema::current().'.billium_inbox_message m WHERE m.partition_id=? AND NOT EXISTS
                    (SELECT FROM '.BilliumSchema::current().'.billium_feed_observation_scope_link l WHERE l.inbox_id=m.id AND l.scope_id=?) LIMIT 1', [$partition->id, $root->id]) !== null) {
                    return new CustodyResult(CustodyDisposition::RecoveryRequired, Rows::int(Rows::field($existing, 'id')), 'held_recovery');
                }
            }
            ObservationScopes::link($db, 'partition_id', $partition->id, $root, $proofDigest);
            // An orphan may have committed after this partition's opening root scanned pre-partition custody.
            // Reattach before replaying an identity so duplicates can hand the recovered tail to a new drain root.
            $this->partitions->attachParkedGaps($db, $partition);
            $partition = $this->partitions->find($db, $partition->id, $e->sellerRef, $e->environment) ?? throw new LogicException('Locked partition vanished');
        }

        if ($existing !== null) {
            return $this->duplicate($db, $e, $this->identity($db, $e) ?? $existing, $root, $proofDigest);
        }

        $status = $changed || $heldCollision
            ? $this->reducer->classifyArrival($e->sourceLineage, $e->sourceSequence, $partition, false, false, $changed, $heldCollision)->status
            : $this->decide($db, $e, $partition);
        $record = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            INSERT INTO {schema}.billium_inbox_message
                (channel, source_authority, source_lineage, seller_ref, environment, external_event_id, content_digest, payload,
                 partition_id, partition_ref, source_sequence, operation_ref, operation_revision, status)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?::jsonb, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (channel, source_authority, source_lineage, seller_ref, environment, external_event_id) DO NOTHING
            RETURNING *
            SQL), [
            $e->channel, $e->sourceAuthority, $e->sourceLineage, $e->sellerRef, $e->environment, $e->eventId, $e->contentDigest, $e->json,
            $partition?->id, $e->partitionRef, $e->sourceSequence,
            $e->operationRef, $e->operationRevision, $status,
        ]);
        if ($record === null) {
            // A concurrent root claimed the same identity (no partition to serialise on): replay it.
            return $this->duplicate($db, $e, $this->identity($db, $e) ?? throw new LogicException('Delivery claim conflict without a committed row'), $root, $proofDigest);
        }
        $id = Rows::int(Rows::field($record, 'id'));

        ObservationScopes::link($db, 'inbox_id', $id, $root, $proofDigest);
        if ($this->reducer->shouldExtendCustody($partition?->id, $status)) {
            /** @var PartitionRow $partition */
            $this->partitions->extendCustody($db, $partition);
            $partition = $this->partitions->find($db, $partition->id, $e->sellerRef, $e->environment) ?? throw new LogicException('Locked partition vanished');
        }
        $earlyResult = $this->reducer->classifyPostInsert($id, $status, $partition?->id, $context->spec()->mode->financial(), $custodyOnly);
        if ($earlyResult !== null) {
            return $earlyResult;
        }
        /** @var PartitionRow $partition */

        return $this->apply($context, $db, $partition, $record, $handler);
    }

    /** Applies the single delivery at accounted_sequence + 1, if it is in custody. */
    public function drain(TransactionContext $context, int $partitionId, CustodyHandler $handler): CustodyResult
    {
        ($this->runner)()->assertCurrent($context, 'platform');
        if (! $context->spec()->mode->financial()) {
            throw new LogicException('Economic apply needs a financial root; raw custody never applies');
        }
        $caller = $context->caller();
        $db = $this->partitions->connection($context);
        $planned = $this->partitions->find($db, $partitionId, $caller->sellerRef, $caller->environment)
            ?? throw new ProblemException(ProblemCode::ReferenceUnknown, 'Unknown partition');
        if (! in_array($planned->sourceAuthority, $caller->sourceAuthorities, true)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'The partition is outside the authenticated source scope');
        }
        $partition = $this->partitions->lock($context, $planned);
        $this->assertSelectedSource($context, $partition->sourceAuthority);
        ObservationScopes::check($context, $partition->sourceAuthority, ObservationScopes::binding($db, 'partition_id', $partition->id));
        if (! $partition->active()) {
            return new CustodyResult(CustodyDisposition::Idle);
        }
        $this->partitions->attachParkedGaps($db, $partition);
        $partition = $this->partitions->find($db, $partition->id, $caller->sellerRef, $caller->environment) ?? throw new LogicException('Locked partition vanished');
        if (! $partition->active()) {
            return new CustodyResult(CustodyDisposition::Idle);
        }
        $record = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT * FROM {schema}.billium_inbox_message
            WHERE partition_id = ? AND source_sequence = ? AND status IN ('ready', 'parked_gap')
            SQL), [$partition->id, $partition->accountedSequence + 1]);

        if ($record === null) {
            return new CustodyResult(CustodyDisposition::Idle);
        }
        ObservationScopes::check($context, $partition->sourceAuthority, ObservationScopes::binding($db, 'inbox_id', Rows::int(Rows::field($record, 'id'))));
        $envelope = InboxEnvelope::from($partition->channel, InboxRecords::payload($record));
        $envelope->authorize($caller);
        $this->assertSelectedSource($context, $envelope->sourceAuthority);

        return $this->apply($context, $db, $partition, $record, $handler);
    }

    /** Retries the earliest parked dependency of one operation; an earlier parked revision blocks a later one. */
    public function retryDependency(TransactionContext $context, int $inboxId, CustodyHandler $handler): CustodyResult
    {
        ($this->runner)()->assertCurrent($context, 'platform');
        if (! $context->spec()->mode->financial()) {
            throw new LogicException('Economic apply needs a financial root; raw custody never applies');
        }
        $caller = $context->caller();
        $db = $this->partitions->connection($context);
        $planned = $db->selectOne('SELECT * FROM '.BilliumSchema::current().'.billium_inbox_message WHERE id = ? AND seller_ref = ? AND environment = ?', [$inboxId, $caller->sellerRef, $caller->environment])
            ?? throw new ProblemException(ProblemCode::ReferenceUnknown, 'Unknown inbox message');
        if (! in_array(Rows::string(Rows::field($planned, 'source_authority')), $caller->sourceAuthorities, true)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'The delivery is outside the authenticated source scope');
        }
        $this->assertSelectedSource($context, Rows::string(Rows::field($planned, 'source_authority')));
        ObservationScopes::check($context, Rows::string(Rows::field($planned, 'source_authority')), ObservationScopes::binding($db, 'inbox_id', $inboxId));
        $partitionId = Rows::field($planned, 'partition_id');
        if ($partitionId === null) {
            return new CustodyResult(CustodyDisposition::Idle, $inboxId, Rows::string(Rows::field($planned, 'status')));
        }
        $partitionRow = $this->partitions->find($db, Rows::int($partitionId), $caller->sellerRef, $caller->environment) ?? throw new LockPlanChanged('Partition is gone');
        if ($partitionRow->state !== 'retired') {
            $this->partitions->lock($context, $partitionRow);
        }
        $record = $db->selectOne('SELECT * FROM '.BilliumSchema::current().'.billium_inbox_message WHERE id = ?', [$inboxId]);
        if ($record !== null && Rows::field($record, 'partition_id') !== $partitionId) {
            throw new LockPlanChanged('Retained delivery moved to another partition generation');
        }
        ObservationScopes::check($context, $partitionRow->sourceAuthority, ObservationScopes::binding($db, 'partition_id', $partitionRow->id));
        ObservationScopes::check($context, $partitionRow->sourceAuthority, ObservationScopes::binding($db, 'inbox_id', $inboxId));
        if ($record === null || Rows::field($record, 'status') !== 'parked_dependency') {
            return new CustodyResult(CustodyDisposition::Idle, $inboxId, $record === null ? null : Rows::string(Rows::field($record, 'status')));
        }
        $envelope = InboxEnvelope::from(Rows::string(Rows::field($record, 'channel')), InboxRecords::payload($record));
        $envelope->authorize($caller);
        $this->assertSelectedSource($context, $envelope->sourceAuthority);
        $this->assertSelectedSource($context, Rows::string(Rows::field($record, 'source_authority')));
        $earlier = $this->earlierParked($db, $record);
        if ($earlier !== null) {
            return new CustodyResult(CustodyDisposition::ParkedDependency, $inboxId, 'parked_dependency', null, null, $earlier);
        }
        if (Rows::int(Rows::field($record, 'attempts')) >= $this->retryBudget) {
            $db->update('UPDATE '.BilliumSchema::current().".billium_inbox_message SET last_error_class = 'retry_budget_exhausted' WHERE id = ?", [$inboxId]);

            return new CustodyResult(CustodyDisposition::ParkedDependency, $inboxId, 'parked_dependency');
        }
        $outcome = $handler->handle($context, InboxRecords::row($record), InboxRecords::payload($record));
        $result = $this->dispose($db, $record, $outcome);
        if ($result->status === 'applied') {
            $result = $result->withDrain(null, $this->laterParked($db, $record));
        }

        return $result;
    }

    /** @param  list<int>  $excludeInboxIds */
    public function nextUnblockedDependency(string $channel, Caller $caller, array $excludeInboxIds = []): ?int
    {
        if (get_object_vars(($this->callers)()->current()) !== get_object_vars($caller)) {
            throw new ProblemException(ProblemCode::AuthDenied, 'Work selection differs from authenticated caller');
        }
        if ($caller->sourceAuthorities === []) {
            return null;
        }
        $authorities = implode(',', array_fill(0, count($caller->sourceAuthorities), '?'));
        $db = $this->partitions->defaultConnection();
        $row = $db->transaction(static function () use ($db, $caller, $channel, $authorities, $excludeInboxIds): mixed {
            RlsSessionContext::apply($db, $caller);

            return $db->selectOne(BilliumSchema::sql(<<<SQL
                SELECT m.id FROM {schema}.billium_inbox_message m
                WHERE m.seller_ref = ? AND m.environment = ? AND m.channel = ?
                  AND m.status = 'parked_dependency' AND m.park_kind = 'operation_revision' AND m.park_ref LIKE 'inbox:%'
                  AND m.partition_id IS NOT NULL
                  AND m.source_authority IN ({$authorities}) AND (m.payload->>'installationRef') = ?
                  AND NOT EXISTS (SELECT FROM {schema}.billium_feed_observation_scope_link l JOIN {schema}.billium_feed_observation_root_scope r ON r.id=l.scope_id
                       WHERE l.inbox_id=m.id AND (r.installation_ref<>? OR NOT (r.intent_owner_namespace IN (SELECT jsonb_array_elements_text(?::jsonb)))))
                  AND NOT (m.id = ANY(?::bigint[]))
                  AND NOT EXISTS (
                    SELECT 1 FROM {schema}.billium_inbox_message m2
                    WHERE m2.channel = m.channel AND m2.source_authority = m.source_authority
                      AND m2.seller_ref = m.seller_ref AND m2.environment = m.environment AND m2.operation_ref = m.operation_ref
                      AND (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=m2.id)
                          IS NOT DISTINCT FROM (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=m.id)
                      AND m2.status = 'parked_dependency' AND m2.operation_revision < m.operation_revision AND m2.id <> m.id)
                ORDER BY m.operation_revision, m.id LIMIT 1
                SQL), [$caller->sellerRef, $caller->environment, $channel, ...$caller->sourceAuthorities,
                $caller->installationRef, $caller->installationRef, json_encode($caller->intentOwnerNamespaces, JSON_THROW_ON_ERROR), '{'.implode(',', $excludeInboxIds).'}']);
        });

        return $row === null ? null : Rows::int(Rows::field($row, 'id'));
    }

    private function apply(TransactionContext $context, Connection $db, PartitionRow $partition, mixed $record, CustodyHandler $handler): CustodyResult
    {
        $sequence = Rows::int(Rows::field($record, 'source_sequence'));
        if ($sequence !== $partition->accountedSequence + 1 || ! $partition->active()) {
            throw new LogicException('Only the next accounted sequence of an active partition is applied');
        }
        $blocking = $this->earlierParked($db, $record);
        // Per-operation order: a later revision never overtakes an earlier parked one, yet the source order still advances.
        $outcome = $blocking !== null
            ? HandlerOutcome::parkedDependency('operation_revision', 'inbox:'.$blocking)
            : $handler->handle($context, InboxRecords::row($record), InboxRecords::payload($record));
        $result = $this->dispose($db, $record, $outcome);
        $this->partitions->account($db, $partition, $sequence);
        $next = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT 1 AS present FROM {schema}.billium_inbox_message
            WHERE partition_id = ? AND source_sequence = ? AND status IN ('ready', 'parked_gap')
            SQL), [$partition->id, $sequence + 1]);

        return $result->withDrain($next === null ? null : $partition->id, $result->status === 'applied' ? $this->laterParked($db, $record) : null);
    }

    /** Records the handler's durable disposition of one delivery. */
    private function dispose(Connection $db, mixed $record, HandlerOutcome $outcome): CustodyResult
    {
        $id = Rows::int(Rows::field($record, 'id'));
        $result = $this->reducer->classifyDisposition($id, $outcome);

        match ($outcome->kind) {
            HandlerOutcomeKind::Applied => $this->applied($db, $id, $outcome),
            HandlerOutcomeKind::ParkedDependency => $this->parked($db, $id, $outcome),
            HandlerOutcomeKind::Conflict => $this->quarantined($db, $id, $outcome),
        };

        return $result;
    }

    private function applied(Connection $db, int $id, HandlerOutcome $outcome): void
    {
        $db->update(BilliumSchema::sql(<<<'SQL'
            UPDATE {schema}.billium_inbox_message SET status = 'applied', result_ref = ?, applied_at = now(), attempts = attempts + 1,
                next_attempt_at = NULL, park_kind = NULL, park_ref = NULL, last_error_class = NULL
            WHERE id = ?
            SQL), [$outcome->reference, $id]);
    }

    private function parked(Connection $db, int $id, HandlerOutcome $outcome): void
    {
        $db->update(BilliumSchema::sql(<<<'SQL'
            UPDATE {schema}.billium_inbox_message SET status = 'parked_dependency', park_kind = ?, park_ref = ?,
                attempts = CASE WHEN status = 'parked_dependency' THEN attempts ELSE attempts + 1 END,
                next_attempt_at = now() + make_interval(secs => ?)
            WHERE id = ?
            SQL), [$outcome->dependencyKind, $outcome->reference, $this->retryBackoffSeconds, $id]);
    }

    private function quarantined(Connection $db, int $id, HandlerOutcome $outcome): void
    {
        $db->update('UPDATE '.BilliumSchema::current().".billium_inbox_message SET status = 'quarantined', last_error_class = ?, attempts = attempts + 1, next_attempt_at = NULL, park_kind = NULL, park_ref = NULL WHERE id = ?", [substr($outcome->reference, 0, 200), $id]);
    }

    /** Status of a new delivery under the locked partition (or none). */
    private function decide(Connection $db, InboxEnvelope $e, ?PartitionRow $partition): string
    {
        $taken = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT 1 AS taken FROM {schema}.billium_inbox_message
            WHERE channel = ? AND source_authority = ? AND source_lineage = ? AND seller_ref = ? AND environment = ? AND partition_ref = ?
              AND source_sequence = ? AND status NOT IN ('held_recovery', 'quarantined')
            SQL), [$e->channel, $e->sourceAuthority, $e->sourceLineage, $e->sellerRef, $e->environment, $e->partitionRef, $e->sourceSequence]);
        $decision = $this->reducer->classifyArrival(
            $e->sourceLineage,
            $e->sourceSequence,
            $partition,
            $taken !== null,
            $partition === null && $taken === null && $this->retiredNamespace($db, $e),
            false,
            false,
        );
        if ($decision->requireRecoveryReason !== null && $partition !== null) {
            $this->partitions->requireRecovery($db, $partition, $decision->requireRecoveryReason);
        }

        return $decision->status;
    }

    private function duplicate(Connection $db, InboxEnvelope $e, mixed $existing, ?stdClass $root, ?string $proof): CustodyResult
    {
        $id = Rows::int(Rows::field($existing, 'id'));
        $prior = ObservationScopes::binding($db, 'inbox_id', $id);
        $existingDigest = Rows::string(Rows::field($existing, 'content_digest'));
        $this->reducer->assertDuplicateProvenance(
            $prior === null ? null : Rows::int($prior->id),
            $root === null ? null : Rows::int($root->id),
            $existingDigest,
            $e->contentDigest,
        );
        ObservationScopes::link($db, 'inbox_id', $id, $root, $proof);
        $status = Rows::string(Rows::field($existing, 'status'));
        $result = Rows::field($existing, 'result_ref');
        $partition = Rows::field($existing, 'partition_id');
        $partitionId = $partition === null ? null : Rows::int($partition);
        $earlierParkedId = $existingDigest === $e->contentDigest && $status === 'parked_dependency' && $partitionId !== null
            ? $this->earlierParked($db, $existing)
            : null;
        $decision = $this->reducer->classifyDuplicate(
            $id,
            $status,
            $result === null ? null : Rows::string($result),
            $existingDigest,
            $e->contentDigest,
            $partitionId,
            $earlierParkedId,
        );
        if ($decision->recordConflict) {
            // The original stays untouched; this delivery is preserved apart.
            $db->insert(BilliumSchema::sql(<<<'SQL'
                INSERT INTO {schema}.billium_inbox_conflict (inbox_id, conflicting_digest, payload) VALUES (?, ?, ?::jsonb)
                ON CONFLICT (inbox_id, conflicting_digest) DO NOTHING
                SQL), [$id, $e->contentDigest, $e->json]);
        }

        return $decision->result;
    }

    private function identity(Connection $db, InboxEnvelope $e): mixed
    {
        return $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT * FROM {schema}.billium_inbox_message
            WHERE channel = ? AND source_authority = ? AND source_lineage = ? AND seller_ref = ? AND environment = ? AND external_event_id = ?
            SQL), [$e->channel, $e->sourceAuthority, $e->sourceLineage, $e->sellerRef, $e->environment, $e->eventId]);
    }

    private function bootstrapOpen(Connection $db, InboxEnvelope $e): bool
    {
        return $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT 1 AS open FROM {schema}.billium_feed_bootstrap_session
            WHERE channel = ? AND source_authority = ? AND seller_ref = ? AND environment = ? AND partition_ref = ?
              AND status IN ('loading', 'verified', 'applying', 'ready')
            SQL), [$e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef]) !== null;
    }

    private function retiredNamespace(Connection $db, InboxEnvelope $e): bool
    {
        return $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT 1 FROM {schema}.billium_feed_partition
            WHERE channel = ? AND source_authority = ? AND seller_ref = ? AND environment = ? AND partition_ref = ? AND state = 'retired'
            SQL), [$e->channel, $e->sourceAuthority, $e->sellerRef, $e->environment, $e->partitionRef]) !== null;
    }

    /** Id of the earliest parked lower revision of the same operation, if any. */
    private function earlierParked(Connection $db, mixed $record): ?int
    {
        $earlier = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT id FROM {schema}.billium_inbox_message
            WHERE channel = ? AND source_authority = ? AND seller_ref = ? AND environment = ? AND operation_ref = ?
              AND (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=billium_inbox_message.id)
                 IS NOT DISTINCT FROM (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=?)
              AND status = 'parked_dependency' AND operation_revision < ? AND id <> ?
            ORDER BY operation_revision, id LIMIT 1
            SQL), [
            Rows::field($record, 'channel'), Rows::field($record, 'source_authority'), Rows::field($record, 'seller_ref'), Rows::field($record, 'environment'),
            Rows::field($record, 'operation_ref'), Rows::field($record, 'id'), Rows::field($record, 'operation_revision'), Rows::field($record, 'id'),
        ]);

        return $earlier === null ? null : Rows::int(Rows::field($earlier, 'id'));
    }

    /** The next parked revision of the same operation to retry after this one resolved. */
    private function laterParked(Connection $db, mixed $record): ?int
    {
        $later = $db->selectOne(BilliumSchema::sql(<<<'SQL'
            SELECT id FROM {schema}.billium_inbox_message
            WHERE channel = ? AND source_authority = ? AND seller_ref = ? AND environment = ? AND operation_ref = ?
              AND (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=billium_inbox_message.id)
                 IS NOT DISTINCT FROM (SELECT scope_id FROM {schema}.billium_feed_observation_scope_link WHERE inbox_id=?)
              AND status = 'parked_dependency' AND operation_revision > ?
            ORDER BY operation_revision, id LIMIT 1
            SQL), [
            Rows::field($record, 'channel'), Rows::field($record, 'source_authority'), Rows::field($record, 'seller_ref'), Rows::field($record, 'environment'),
            Rows::field($record, 'operation_ref'), Rows::field($record, 'id'), Rows::field($record, 'operation_revision'),
        ]);

        return $later === null ? null : Rows::int(Rows::field($later, 'id'));
    }
}
