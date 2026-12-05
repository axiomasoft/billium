import 'dart:convert';

import 'package:crypto/crypto.dart';

import 'generated/problem_codes.g.dart';
import 'jcs.dart';
import 'money.dart';
import 'problem_exception.dart';

final RegExp _isoDatePattern = RegExp(r'^(\d{4})-(\d{2})-(\d{2})$');
final RegExp _utcTimestampPattern = RegExp(
  r'^(\d{4})-(\d{2})-(\d{2})T([0-2]\d):([0-5]\d):([0-5]\d)(?:\.(\d{1,6}))?Z$',
);
final RegExp _equivalentAmountPattern = RegExp(
  r'^-?(0|[1-9][0-9]*)(?:\.([0-9]+))?$',
);

/// Parses a MoneyWire object for `billium.accounting.fact.v1`, allowing equivalent
/// decimal representations (e.g. `"146400.0"` and `"146400.00"` for `RUB`) while
/// rejecting non-zero fractional digits beyond the currency scale.
Money equivalentMoneyFromWire(Object? wire) {
  if (wire is! Map) {
    throw const ProblemException(
      ProblemCode.moneyScaleInvalid,
      'MoneyWire must be an object',
    );
  }
  if (wire.length != 2 ||
      !wire.containsKey('amount') ||
      !wire.containsKey('currency')) {
    throw const ProblemException(
      ProblemCode.moneyScaleInvalid,
      'MoneyWire has exactly amount and currency',
    );
  }
  final amount = wire['amount'];
  final currency = wire['currency'];
  if (amount is! String) {
    throw const ProblemException(
      ProblemCode.moneyScaleInvalid,
      'amount must be a JSON string',
    );
  }
  if (currency is! String) {
    throw const ProblemException(
      ProblemCode.moneyScaleInvalid,
      'currency must be a string',
    );
  }

  final unit = Currency.of(currency);
  final match = _equivalentAmountPattern.firstMatch(amount);
  if (match == null) {
    throw ProblemException(
      ProblemCode.moneyScaleInvalid,
      "amount '$amount' does not match the scale of ${unit.code}",
    );
  }

  final negative = amount.startsWith('-');
  final intPart = match.group(1)!;
  final fracPart = match.group(2) ?? '';
  if (fracPart.length > unit.scale) {
    final excess = fracPart.substring(unit.scale);
    for (var i = 0; i < excess.length; i++) {
      if (excess.codeUnitAt(i) != 0x30) {
        throw ProblemException(
          ProblemCode.moneyScaleInvalid,
          "amount '$amount' has non-zero remainder beyond the scale of ${unit.code}",
        );
      }
    }
  }

  final scaledFrac = fracPart.length >= unit.scale
      ? fracPart.substring(0, unit.scale)
      : fracPart.padRight(unit.scale, '0');
  final minor = BigInt.parse('$intPart$scaledFrac');
  if (negative && minor == BigInt.zero) {
    throw const ProblemException(
      ProblemCode.moneyScaleInvalid,
      'negative zero is not allowed',
    );
  }

  return Money(negative ? -minor : minor, unit);
}

/// Validates Gregorian calendar dates, UTC timestamps, and canonical `sourceFactRef`
/// for `billium.accounting.fact.v1` envelopes.
void validateAccountingFactWire(Map<String, Object?> raw) {
  _requireCalendarDate(raw['economicDate']! as String, 'economicDate');
  _requireUtcTimestamp(raw['occurredAt']! as String, 'occurredAt');

  final servicePeriod = raw['servicePeriod'];
  if (servicePeriod is Map) {
    _requireCalendarDate(
      servicePeriod['startDate']! as String,
      'servicePeriod.startDate',
    );
    _requireCalendarDate(
      servicePeriod['endDate']! as String,
      'servicePeriod.endDate',
    );
  }

  final settledAdvanceRefs = raw['settledAdvanceRefs'];
  if (settledAdvanceRefs is List) {
    for (var i = 0; i < settledAdvanceRefs.length; i++) {
      final entry = settledAdvanceRefs[i];
      if (entry is Map) {
        _requireCalendarDate(
          entry['docDate']! as String,
          'settledAdvanceRefs[$i].docDate',
        );
      }
    }
  }

  final canonicalTuple = canonicalizeValue({
    'aggregateRef': raw['aggregateRef'],
    'environment': raw['environment'],
    'factType': raw['factType'],
    'installationRef': raw['installationRef'],
    'revision': raw['revision'],
    'sellerRef': raw['sellerRef'],
  });
  final expectedSourceFactRef =
      'sha256:${sha256.convert(utf8.encode(canonicalTuple))}';
  if (raw['sourceFactRef'] != expectedSourceFactRef) {
    throw const ProblemException(
      ProblemCode.validationInvalid,
      'sourceFactRef differs from the canonical identity tuple digest',
    );
  }
}

void _requireCalendarDate(String value, String field) {
  final match = _isoDatePattern.firstMatch(value);
  if (match == null) {
    throw ProblemException(
      ProblemCode.validationInvalid,
      '$field must be a valid YYYY-MM-DD calendar date',
    );
  }
  final year = int.parse(match.group(1)!);
  final month = int.parse(match.group(2)!);
  final day = int.parse(match.group(3)!);
  final parsed = DateTime.utc(year, month, day);
  if (year < 1 ||
      parsed.year != year ||
      parsed.month != month ||
      parsed.day != day) {
    throw ProblemException(
      ProblemCode.validationInvalid,
      '$field is not a valid Gregorian calendar date: $value',
    );
  }
}

void _requireUtcTimestamp(String value, String field) {
  final match = _utcTimestampPattern.firstMatch(value);
  if (match == null) {
    throw ProblemException(
      ProblemCode.validationInvalid,
      '$field must be a valid UTC ISO-8601 timestamp',
    );
  }
  final year = int.parse(match.group(1)!);
  final month = int.parse(match.group(2)!);
  final day = int.parse(match.group(3)!);
  final hour = int.parse(match.group(4)!);
  final parsed = DateTime.utc(year, month, day);
  if (year < 1 ||
      parsed.year != year ||
      parsed.month != month ||
      parsed.day != day ||
      hour > 23) {
    throw ProblemException(
      ProblemCode.validationInvalid,
      '$field is not a valid UTC calendar timestamp: $value',
    );
  }
}
