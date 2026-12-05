import 'dart:convert';

import 'package:crypto/crypto.dart';

import 'codec.dart';
import 'generated/envelopes.g.dart';
import 'jcs.dart';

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
}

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
  String computeEconomicContentSha256() {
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
            'startDate': servicePeriod!['startDate'],
            'endDate': servicePeriod!['endDate'],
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

  static Map<String, Object?> _normalizeSettledAdvance(
    Map<String, Object?> item,
  ) => <String, Object?>{
    'docNo': item['docNo'],
    'docDate': item['docDate'],
    'settledGrossMinor': item['settledGrossMinor'],
    'sourceFactRef': item['sourceFactRef'],
  };
}
