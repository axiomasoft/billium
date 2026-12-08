<?php

declare(strict_types=1);

namespace Billium\Ledger\Internal\Observation;

use Billium\Contracts\Data\Envelopes\PaymentObservation;
use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Billium\Core\Contracts\Runner\TransactionContext;
use Billium\Core\Data\Runtime\FinancialScope;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Database\RlsSessionContext;
use Illuminate\Database\Connection;
use Illuminate\Database\Query\Builder;
use Packman\Attributes\Internal;

#[Internal]
final class ObservationOwnership
{
    /**
     * SQL expression of an owner binding's primary key for the observed operation behind the given table alias.
     * It must stay identical to the key billium_claim_observation_owner() derives, so a lookup by it uses the
     * primary key instead of scanning every binding.
     *
     * @param  literal-string  $alias
     * @return literal-string
     */
    public static function bindingKey(string $alias): string
    {
        return "encode(sha256(convert_to(jsonb_build_array({$alias}.seller_ref,{$alias}.environment,{$alias}.source_authority,{$alias}.operation_ref)::text,'UTF8')),'hex')";
    }

    /**
     * @param  list<PaymentObservation>  $items
     * @return list<PaymentObservation>
     */
    public static function legacyRevisions(Connection $db, FinancialScope $scope, array $items): array
    {
        if ($items === [] || $scope->sellerRef === null || $scope->environment === null) {
            return [];
        }

        return $db->transaction(static function () use ($db, $scope, $items): array {
            $db->statement('SET TRANSACTION READ ONLY');
            RlsSessionContext::applyForValues($db, $scope->installationRef, $scope->sellerRef, $scope->environment, [
                'billium.intent_owner_namespace' => $scope->intentOwnerNamespace ?? '',
            ]);

            return array_values(array_filter($items, static fn (PaymentObservation $o): bool => [
                $o->installationRef, $o->sellerRef, $o->environment, $o->sourceAuthority,
            ] === [$scope->installationRef, $scope->sellerRef, $scope->environment, $scope->sourceAuthority]
                && self::hasLegacyRevision($db, $o)));
        });
    }

    public static function hasLegacyRevision(Connection $db, PaymentObservation $o): bool
    {
        return $db->table(BilliumSchema::qualify('billium_observed_payment').' as p')->where('p.installation_ref', $o->installationRef)->where('p.seller_ref', $o->sellerRef)
            ->where('p.environment', $o->environment)->where('p.source_authority', $o->sourceAuthority)->where('p.provider_account_ref', $o->providerAccountRef)
            ->where('p.operation_ref', $o->operationRef)->whereNotExists(static fn (Builder $q) => $q->selectRaw('1')
            ->from(BilliumSchema::qualify('billium_observation_owner_binding').' as b')->whereRaw('b.operation_key = '.self::bindingKey('p'))
            ->whereColumn('b.seller_ref', 'p.seller_ref')->whereColumn('b.environment', 'p.environment')
            ->whereColumn('b.source_authority', 'p.source_authority')->whereColumn('b.operation_ref', 'p.operation_ref'))->exists();
    }

    public static function prove(Connection $db, TransactionContext $ctx, PaymentObservation $o, string $proof): void
    {
        $expected = $ctx->spec()->financialScope;
        if ($expected === null || $expected->intentOwnerNamespace === null || $expected->installationRef !== $o->installationRef || $expected->sellerRef !== $o->sellerRef
            || $expected->environment !== $o->environment || $expected->sourceAuthority !== $o->sourceAuthority) {
            throw new ProblemException(ProblemCode::AuthDenied, 'Original revision proof differs from admitted scope');
        }
        $verdict = $db->scalar('SELECT '.BilliumSchema::current().'.billium_prove_observation_revision(?,?,?,?,?,?,?,?,?::jsonb,?)', [
            $o->installationRef, $o->sellerRef, $o->environment, $o->sourceAuthority, $o->providerAccountRef, $o->operationRef, $o->originalPaymentRef ?? $o->operationRef,
            $expected->intentOwnerNamespace, json_encode($o->raw, JSON_THROW_ON_ERROR), $proof]);
        if ($verdict === 'denied') {
            throw new ProblemException(ProblemCode::ObservationConflict, 'Original revision already has a different verified owner');
        }
    }

    public static function check(Connection $db, TransactionContext $context, PaymentObservation $observation): void
    {
        $caller = $context->caller();
        $binding = $db->selectOne('SELECT '.BilliumSchema::current().'.billium_claim_observation_owner(?,?,?,?,?,?,?,?,?::jsonb) AS verdict', [
            $caller->installationRef, $caller->sellerRef, $caller->environment, $observation->sourceAuthority, $observation->providerAccountRef,
            $observation->operationRef, $observation->originalPaymentRef ?? $observation->operationRef, $context->spec()->financialScope?->intentOwnerNamespace,
            json_encode($observation->raw, JSON_THROW_ON_ERROR),
        ]);
        $verdict = is_object($binding) ? ($binding->verdict ?? null) : null;
        if ($verdict !== 'accepted') {
            throw new ProblemException($verdict === 'unproven' ? ProblemCode::RecoveryRequired : ProblemCode::ObservationConflict,
                'Economic operation and original charge need a matching immutable observation owner');
        }
    }
}
