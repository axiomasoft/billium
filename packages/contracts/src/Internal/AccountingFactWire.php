<?php

declare(strict_types=1);

namespace Billium\Contracts\Internal;

use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Packman\Attributes\Internal;
use stdClass;

/**
 * Semantic wire validation for `billium.accounting.fact.v1` envelopes:
 * real Gregorian calendar dates, strict UTC timestamps, and canonical `sourceFactRef`.
 */
#[Internal]
final class AccountingFactWire
{
    public static function validate(stdClass $value): void
    {
        self::requireCalendarDate(self::text($value->economicDate ?? null, 'economicDate'), 'economicDate');
        self::requireUtcTimestamp(self::text($value->occurredAt ?? null, 'occurredAt'), 'occurredAt');

        $servicePeriod = $value->servicePeriod ?? null;
        if ($servicePeriod instanceof stdClass) {
            self::requireCalendarDate(self::text($servicePeriod->startDate ?? null, 'servicePeriod.startDate'), 'servicePeriod.startDate');
            self::requireCalendarDate(self::text($servicePeriod->endDate ?? null, 'servicePeriod.endDate'), 'servicePeriod.endDate');
        }

        $settledAdvanceRefs = $value->settledAdvanceRefs ?? null;
        if (is_array($settledAdvanceRefs)) {
            foreach ($settledAdvanceRefs as $index => $entry) {
                if ($entry instanceof stdClass) {
                    $field = "settledAdvanceRefs[{$index}].docDate";
                    self::requireCalendarDate(self::text($entry->docDate ?? null, $field), $field);
                }
            }
        }

        $canonicalTuple = Jcs::canonicalize([
            'aggregateRef' => $value->aggregateRef ?? null,
            'environment' => $value->environment ?? null,
            'factType' => $value->factType ?? null,
            'installationRef' => $value->installationRef ?? null,
            'revision' => $value->revision ?? null,
            'sellerRef' => $value->sellerRef ?? null,
        ]);
        $expectedSourceFactRef = 'sha256:'.hash('sha256', $canonicalTuple);
        if (($value->sourceFactRef ?? null) !== $expectedSourceFactRef) {
            throw new ProblemException(
                ProblemCode::ValidationInvalid,
                'sourceFactRef differs from the canonical identity tuple digest',
            );
        }
    }

    private static function requireCalendarDate(string $value, string $field): void
    {
        if (preg_match('/^(\d{4})-(\d{2})-(\d{2})$/D', $value, $parts) !== 1) {
            throw new ProblemException(ProblemCode::ValidationInvalid, "{$field} must be a valid YYYY-MM-DD calendar date");
        }
        $year = (int) $parts[1];
        $month = (int) $parts[2];
        $day = (int) $parts[3];
        if ($year < 1 || ! checkdate($month, $day, $year)) {
            throw new ProblemException(ProblemCode::ValidationInvalid, "{$field} is not a valid Gregorian calendar date: {$value}");
        }
    }

    private static function requireUtcTimestamp(string $value, string $field): void
    {
        if (preg_match('/^(\d{4})-(\d{2})-(\d{2})T([0-2]\d):([0-5]\d):([0-5]\d)(?:\.(\d{1,6}))?Z$/D', $value, $parts) !== 1) {
            throw new ProblemException(ProblemCode::ValidationInvalid, "{$field} must be a valid UTC ISO-8601 timestamp");
        }
        $year = (int) $parts[1];
        $month = (int) $parts[2];
        $day = (int) $parts[3];
        $hour = (int) $parts[4];
        if ($year < 1 || ! checkdate($month, $day, $year) || $hour > 23) {
            throw new ProblemException(ProblemCode::ValidationInvalid, "{$field} is not a valid UTC calendar timestamp: {$value}");
        }
    }

    private static function text(mixed $value, string $field): string
    {
        if (! is_string($value)) {
            throw new ProblemException(ProblemCode::ValidationInvalid, "{$field} must be a string");
        }

        return $value;
    }
}
