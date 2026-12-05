<?php

declare(strict_types=1);

namespace Billium\Contracts\Internal;

use Billium\Contracts\Data\Currency;
use Billium\Contracts\Data\Money;
use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;
use Packman\Attributes\Internal;
use stdClass;

/**
 * Parses MoneyWire for `billium.accounting.fact.v1`, allowing equivalent decimal representations
 * (e.g. `146400.0` and `146400.00` for `RUB`) while rejecting non-zero fractional remainders
 * beyond the currency scale.
 */
#[Internal]
final class AccountingMoney
{
    private const string MAX = '9223372036854775807';

    private const string MIN_DIGITS = '9223372036854775808';

    /**
     * @throws ProblemException billium.money.scale_invalid for a form or sub-minor violation, billium.validation.invalid beyond int64
     */
    public static function fromWire(mixed $wire): Money
    {
        $members = $wire instanceof stdClass ? get_object_vars($wire) : (is_array($wire) ? $wire : null);
        if ($members === null || array_is_list($members) && $members !== []) {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, 'MoneyWire must be an object');
        }
        $keys = array_map(strval(...), array_keys($members));
        sort($keys);
        if ($keys !== ['amount', 'currency']) {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, 'MoneyWire has exactly amount and currency');
        }
        $amount = $members['amount'];
        $code = $members['currency'];
        if (! is_string($amount)) {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, 'amount must be a JSON string');
        }
        if (! is_string($code)) {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, 'currency must be a string');
        }

        return self::parseEquivalent($amount, $code);
    }

    /**
     * @throws ProblemException
     */
    public static function parseEquivalent(string $amount, string $currencyCode): Money
    {
        $currency = Currency::of($currencyCode);
        if (preg_match('/^-?(0|[1-9][0-9]*)(?:\.([0-9]+))?$/D', $amount, $matches) !== 1) {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, "amount '{$amount}' does not match the scale of {$currency->code}");
        }

        $negative = $amount[0] === '-';
        $intPart = $matches[1];
        $fracPart = $matches[2] ?? '';

        if (strlen($fracPart) > $currency->scale) {
            $excess = substr($fracPart, $currency->scale);
            if (ltrim($excess, '0') !== '') {
                throw new ProblemException(
                    ProblemCode::MoneyScaleInvalid,
                    "amount '{$amount}' has non-zero remainder beyond the scale of {$currency->code}",
                );
            }
            $scaledFrac = substr($fracPart, 0, $currency->scale);
        } else {
            $scaledFrac = str_pad($fracPart, $currency->scale, '0', STR_PAD_RIGHT);
        }

        $digits = ltrim($intPart.$scaledFrac, '0');
        if ($negative && $digits === '') {
            throw new ProblemException(ProblemCode::MoneyScaleInvalid, 'negative zero is not allowed');
        }

        $limit = $negative ? self::MIN_DIGITS : self::MAX;
        if (strlen($digits) > strlen($limit) || strlen($digits) === strlen($limit) && strcmp($digits, $limit) > 0) {
            throw new ProblemException(ProblemCode::ValidationInvalid, 'amount is outside the int64 range of minor units');
        }

        return new Money($digits === '' ? 0 : (int) ($negative ? '-'.$digits : $digits), $currency);
    }
}
