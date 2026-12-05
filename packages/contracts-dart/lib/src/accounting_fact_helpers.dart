import 'dart:convert';

import 'package:crypto/crypto.dart';

import 'codec.dart';
import 'generated/envelopes.g.dart';
import 'generated/problem_codes.g.dart';
import 'jcs.dart';
import 'money.dart';
import 'problem_exception.dart';

/// Settled advance invoice metadata for populating line 5b (PP RF No. 26).
final class SettledAdvanceRef {
  /// Creates a settled advance reference.
  const SettledAdvanceRef({
    required this.docNo,
    required this.docDate,
    required this.vatRateCode,
    required this.settledGrossMinor,
    this.sourceFactRef,
  });

  /// Parses a settled advance entry from decoded JSON.
  factory SettledAdvanceRef.fromJson(Map<String, Object?> json) =>
      SettledAdvanceRef(
        docNo: json['docNo']! as String,
        docDate: json['docDate']! as String,
        vatRateCode: json['vatRateCode']! as String,
        settledGrossMinor: json['settledGrossMinor']! as String,
        sourceFactRef: json['sourceFactRef'] as String?,
      );

  /// Advance invoice document number.
  final String docNo;

  /// Advance invoice document date (`YYYY-MM-DD`).
  final String docDate;

  /// Advance VAT rate code (e.g. `VAT_22_122`).
  final String vatRateCode;

  /// Settled gross amount in minor units as a decimal string.
  final String settledGrossMinor;

  /// Optional `sourceFactRef` of the advance payment fact.
  final String? sourceFactRef;

  /// Converts this entry to a JSON-encodable map.
  Map<String, Object?> toJson() => {
    'docNo': docNo,
    'docDate': docDate,
    'vatRateCode': vatRateCode,
    'settledGrossMinor': settledGrossMinor,
    if (sourceFactRef != null) 'sourceFactRef': sourceFactRef,
  };
}

/// Deterministic digest helpers for `billium.accounting.fact.v1`.
abstract final class AccountingFactV1Digest {
  /// Computes the canonical `sourceFactRef` over the 6-field identity tuple,
  /// independent of transport `cursorSeq`.
  static String computeSourceFactRef({
    required String aggregateRef,
    required String environment,
    required String factType,
    required String installationRef,
    required int revision,
    required String sellerRef,
  }) {
    final canonical = canonicalizeValue({
      'aggregateRef': aggregateRef,
      'environment': environment,
      'factType': factType,
      'installationRef': installationRef,
      'revision': revision,
      'sellerRef': sellerRef,
    });
    return 'sha256:${sha256.convert(utf8.encode(canonical))}';
  }

  /// Computes the transport envelope `digest` (`Codec.digestJson` / `snapshotDigest`)
  /// over the canonical JSON without the top-level `digest` field.
  static String computeEnvelopeDigest(Map<String, Object?> envelope) {
    final copy = Map<String, Object?>.of(envelope)..remove('digest');
    return 'sha256:${sha256.convert(utf8.encode(canonicalizeValue(copy)))}';
  }

  /// Computes the cursor-independent `economicContentSha256` from a raw wire map,
  /// normalizing equivalent decimal `MoneyWire` representations (e.g. `146400.0`
  /// and `146400.00` for `RUB`) to `{currency, minorUnits}`.
  static String computeEconomicContentSha256FromMap(Map<String, Object?> raw) {
    final moneyWire = raw['money']! as Map<String, Object?>;
    final money = _parseNormalizedMoney(
      moneyWire['amount']! as String,
      moneyWire['currency']! as String,
    );
    return _computeEconomicProjectionSha256(
      aggregateRef: raw['aggregateRef']! as String,
      environment: raw['environment']! as String,
      factType: raw['factType']! as String,
      installationRef: raw['installationRef']! as String,
      revision: raw['revision']! as int,
      sellerRef: raw['sellerRef']! as String,
      buyerPartyRef: raw['buyerPartyRef']! as String,
      billiumLegalDocId: raw['billiumLegalDocId'] as String?,
      contractRef: raw['contractRef'] as String?,
      originalFactRef: raw['originalFactRef'] as String?,
      economicDate: raw['economicDate']! as String,
      settlementChannel: raw['settlementChannel'] as String?,
      revenueRecognitionPolicy: raw['revenueRecognitionPolicy'] as String?,
      servicePeriod: raw['servicePeriod'] as Map<String, Object?>?,
      money: money,
      taxContext: raw['taxContext']! as Map<String, Object?>,
      advancePaymentRefs: raw['advancePaymentRefs'] as List<Object?>?,
      settledAdvanceRefs: raw['settledAdvanceRefs'] as List<Object?>?,
    );
  }
}

final RegExp _decimalAmountPattern = RegExp(
  r'^-?(0|[1-9][0-9]*)(?:\.([0-9]+))?$',
);

Money _parseNormalizedMoney(String amount, String currencyCode) {
  final unit = Currency.of(currencyCode);
  final match = _decimalAmountPattern.firstMatch(amount);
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

String _computeEconomicProjectionSha256({
  required String aggregateRef,
  required String environment,
  required String factType,
  required String installationRef,
  required int revision,
  required String sellerRef,
  required String buyerPartyRef,
  required String? billiumLegalDocId,
  required String? contractRef,
  required String? originalFactRef,
  required String economicDate,
  required String? settlementChannel,
  required String? revenueRecognitionPolicy,
  required Map<String, Object?>? servicePeriod,
  required Money money,
  required Map<String, Object?> taxContext,
  required List<Object?>? advancePaymentRefs,
  required List<Object?>? settledAdvanceRefs,
}) {
  final normalizedAdvances = <String>[
    for (final ref in advancePaymentRefs ?? const <Object?>[]) ref as String,
  ]..sort((a, b) => canonicalizeValue(a).compareTo(canonicalizeValue(b)));

  final normalizedSettled = <Map<String, Object?>>[
    for (final item in settledAdvanceRefs ?? const <Object?>[])
      _normalizeSettledAdvance(item! as Map<String, Object?>),
  ]..sort((a, b) => canonicalizeValue(a).compareTo(canonicalizeValue(b)));

  final normalizedServicePeriod = servicePeriod == null
      ? null
      : <String, Object?>{
          'startDate': servicePeriod['startDate'],
          'endDate': servicePeriod['endDate'],
        };

  final projection = <String, Object?>{
    'aggregateRef': aggregateRef,
    'environment': environment,
    'factType': factType,
    'installationRef': installationRef,
    'revision': revision,
    'sellerRef': sellerRef,
    'buyerPartyRef': buyerPartyRef,
    'billiumLegalDocId': billiumLegalDocId,
    'contractRef': contractRef,
    'originalFactRef': originalFactRef,
    'economicDate': economicDate,
    'settlementChannel': settlementChannel,
    'revenueRecognitionPolicy': revenueRecognitionPolicy,
    'servicePeriod': normalizedServicePeriod,
    'money': <String, Object?>{
      'currency': money.currency.code,
      'minorUnits': money.minor.toString(),
    },
    'taxContext': <String, Object?>{
      'taxabilityClass': taxContext['taxabilityClass'],
      'priceIncludesVat': taxContext['priceIncludesVat'],
    },
    'advancePaymentRefs': normalizedAdvances,
    'settledAdvanceRefs': normalizedSettled,
  };

  return 'sha256:${sha256.convert(utf8.encode(canonicalizeValue(projection)))}';
}

Map<String, Object?> _normalizeSettledAdvance(Map<String, Object?> item) =>
    <String, Object?>{
      'docNo': item['docNo'],
      'docDate': item['docDate'],
      'settledGrossMinor': item['settledGrossMinor'],
      'sourceFactRef': item['sourceFactRef'],
    };

/// Domain helpers on [AccountingFactV1] for `sourceFactRef`, `economicContentSha256`,
/// `digest` verification, and settled advance metadata.
extension AccountingFactV1Helpers on AccountingFactV1 {
  /// Recomputes `sourceFactRef` from the 6-field identity tuple.
  String computeSourceFactRef() => AccountingFactV1Digest.computeSourceFactRef(
    aggregateRef: aggregateRef,
    environment: environment,
    factType: factType,
    installationRef: installationRef,
    revision: revision,
    sellerRef: sellerRef,
  );

  /// Computes the cursor-independent `economicContentSha256` over the normalized
  /// economic field whitelist (`sha256(Rfc8785Jcs(normalizedEconomicFields))`).
  String computeEconomicContentSha256() => _computeEconomicProjectionSha256(
    aggregateRef: aggregateRef,
    environment: environment,
    factType: factType,
    installationRef: installationRef,
    revision: revision,
    sellerRef: sellerRef,
    buyerPartyRef: buyerPartyRef,
    billiumLegalDocId: billiumLegalDocId,
    contractRef: contractRef,
    originalFactRef: originalFactRef,
    economicDate: economicDate,
    settlementChannel: settlementChannel,
    revenueRecognitionPolicy: revenueRecognitionPolicy,
    servicePeriod: servicePeriod,
    money: money,
    taxContext: taxContext,
    advancePaymentRefs: advancePaymentRefs,
    settledAdvanceRefs: settledAdvanceRefs,
  );

  /// Verifies both the envelope transport `digest` (`Codec.digest(raw)`) and
  /// the canonical `sourceFactRef` identity digest.
  bool verifyDigest([Codec codec = const Codec()]) =>
      digest == codec.digest(raw) && verifySourceFactRef();

  /// Verifies that `sourceFactRef` matches `computeSourceFactRef()`.
  bool verifySourceFactRef() => sourceFactRef == computeSourceFactRef();

  /// Typed view of `settledAdvanceRefs`.
  List<SettledAdvanceRef> get parsedSettledAdvanceRefs => [
    for (final item in settledAdvanceRefs ?? const <Object?>[])
      SettledAdvanceRef.fromJson(item! as Map<String, Object?>),
  ];

  /// Optional VAT rate code hint from `taxContext`.
  String? get vatRateCode => taxContext['vatRateCode'] as String?;
}
