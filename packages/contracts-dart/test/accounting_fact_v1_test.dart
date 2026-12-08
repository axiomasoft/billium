import 'dart:convert';
import 'dart:io';

import 'package:billium_contracts/billium_contracts.dart';
import 'package:test/test.dart';

void main() {
  const codec = Codec();
  final codec202612 = Codec.forRevision('2026-12');

  List<Map<String, Object?>> loadExamples() => (jsonDecode(
    File('../../specs/versions/0.3.0/examples/accounting/fact_v1_examples.json')
        .readAsStringSync(),
  ) as List<Object?>).cast<Map<String, Object?>>();

  test('accounting is unavailable in the 2026-12 revision', () {
    expect(
      () => codec202612.decode(jsonEncode(loadExamples().first)),
      throwsA(isA<ProblemException>()),
    );
  });

  test('round-trips all 10 AccountingFactV1 fact types in 2027-01', () {
    final examples = loadExamples();
    expect(examples, hasLength(10));
    final factTypes = <String>{};

    for (final raw in examples) {
      final decoded = codec.decode(jsonEncode(raw));
      expect(decoded, isA<AccountingFactV1>());
      final fact = decoded as AccountingFactV1;
      factTypes.add(fact.factType);
      expect(fact.verifyDigest(codec), isTrue);
      expect(fact.computeSourceFactRef(), fact.sourceFactRef);
      expect(fact.computeEconomicContentSha256(), startsWith('sha256:'));

      final reencoded = codec.encode(fact);
      final redecoded = codec.decode(reencoded) as AccountingFactV1;
      expect(redecoded.raw, fact.raw);
    }

    expect(factTypes, {
      'payment.captured',
      'refund.succeeded',
      'invoice.issued',
      'credit_note.issued',
      'write_off.recorded',
      'allocation.applied',
      'allocation.reversed',
      'exposure.over_refund',
      'exposure.over_capture',
      'exposure.discrepancy',
    });
  });

  test('parses settledAdvanceRefs (line 5b), deferred 98.01 policy, and 2026 VAT codes', () {
    final examples = loadExamples();
    final invoice = codec.decode(
      jsonEncode(examples.firstWhere((e) => e['factType'] == 'invoice.issued')),
    ) as AccountingFactV1;
    expect(invoice.revenueRecognitionPolicy, 'UPFRONT_ACT_DEFERRED_98_01');
    expect(invoice.vatRateCode, 'VAT_22');
    final settled = invoice.parsedSettledAdvanceRefs;
    expect(settled, hasLength(2));
    expect(settled[0].docNo, 'АВ-2026/0401');
    expect(settled[0].vatRateCode, 'VAT_22_122');
    expect(settled[0].settledGrossMinor, '7320000');

    final creditNote = codec.decode(
      jsonEncode(
        examples.firstWhere((e) => e['factType'] == 'credit_note.issued'),
      ),
    ) as AccountingFactV1;
    expect(creditNote.vatRateCode, 'VAT_20_ARCHIVE_2025');
    expect(creditNote.originalFactRef, startsWith('sha256:'));
  });

  test('round-trips SubledgerReconciliationSnapshotV1', () {
    final raw = <String, Object?>{
      'schema': 'billium.reconciliation.subledger_balance.v1',
      'atCursorSeq': '10450',
      'openReceivablesMinor': '14640000',
      'unappliedCashMinor': '7320000',
      'openExposuresMinor': '0',
      'currency': 'RUB',
    };
    raw['digest'] = codec.digest(raw);

    final decoded = codec.decode(jsonEncode(raw));
    expect(decoded, isA<SubledgerReconciliationSnapshotV1>());
    final snapshot = decoded as SubledgerReconciliationSnapshotV1;
    expect(snapshot.atCursorSeq, '10450');
    expect(snapshot.currency, 'RUB');
    expect(codec.decode(codec.encode(snapshot)).raw, snapshot.raw);
  });

  group('negative schema and subledger isolation barriers', () {
    Map<String, Object?> validBase() =>
        Map<String, Object?>.of(loadExamples().first);

    void expectProblem(Map<String, Object?> raw, ProblemCode expected) {
      expect(
        () => codec.decode(jsonEncode(raw)),
        throwsA(
          isA<ProblemException>().having((e) => e.problem, 'problem', expected),
        ),
      );
    }

    test('rejects GL account fields (debitAccount, creditAccount) via additionalProperties: false', () {
      for (final key in ['debitAccount', 'creditAccount']) {
        final raw = validBase()..[key] = '62.01';
        raw['digest'] = codec.digest(raw);
        expectProblem(raw, ProblemCode.validationInvalid);
      }
    });

    test('rejects credit_note.issued and refund.succeeded without non-null originalFactRef', () {
      for (final factType in ['credit_note.issued', 'refund.succeeded']) {
        final withNull = Map<String, Object?>.of(
          loadExamples().firstWhere((e) => e['factType'] == factType),
        );
        withNull['originalFactRef'] = null;
        withNull['digest'] = codec.digest(withNull);
        expectProblem(withNull, ProblemCode.validationInvalid);

        final withMissing = Map<String, Object?>.of(
          loadExamples().firstWhere((e) => e['factType'] == factType),
        )..remove('originalFactRef');
        withMissing['digest'] = codec.digest(withMissing);
        expectProblem(withMissing, ProblemCode.validationInvalid);
      }
    });

    test('rejects impossible calendar dates and timestamps while accepting valid leap day', () {
      final leap = validBase()
        ..['economicDate'] = '2024-02-29'
        ..['occurredAt'] = '2024-02-29T10:00:00Z';
      leap['digest'] = codec.digest(leap);
      expect(codec.decode(jsonEncode(leap)), isA<AccountingFactV1>());

      for (final badDate in [
        '2026-02-31',
        '2026-02-29',
        '1900-02-29',
        '2026-04-31',
        '2026-13-01',
      ]) {
        final raw = validBase()..['economicDate'] = badDate;
        raw['digest'] = codec.digest(raw);
        expectProblem(raw, ProblemCode.validationInvalid);
      }

      for (final badTs in [
        '2026-99-31T99:99:99Z',
        '2026-02-29T10:00:00Z',
        '2026-04-02T24:00:00Z',
        '2026-04-02T12:14:22+03:00',
        '2026-04-02T09:14:22+00:00',
      ]) {
        final raw = validBase()..['occurredAt'] = badTs;
        raw['digest'] = codec.digest(raw);
        expectProblem(raw, ProblemCode.validationInvalid);
      }

      final badPeriod = validBase()
        ..['servicePeriod'] = {
          'startDate': '2026-04-31',
          'endDate': '2026-05-01',
        };
      badPeriod['digest'] = codec.digest(badPeriod);
      expectProblem(badPeriod, ProblemCode.validationInvalid);

      final invoice = Map<String, Object?>.of(
        loadExamples().firstWhere((e) => e['factType'] == 'invoice.issued'),
      );
      final settled = (invoice['settledAdvanceRefs']! as List)
          .map((e) => Map<String, Object?>.of(e! as Map<String, Object?>))
          .toList();
      settled[0]['docDate'] = '2026-02-30';
      invoice['settledAdvanceRefs'] = settled;
      invoice['digest'] = codec.digest(invoice);
      expectProblem(invoice, ProblemCode.validationInvalid);
    });

    test('rejects numeric cursorSeq and invalid MoneyWire forms (-0.00, +100.00, float, wrong scale)', () {
      final numCursor = validBase()..['cursorSeq'] = 10401;
      numCursor['digest'] = codec.digest(numCursor);
      expectProblem(numCursor, ProblemCode.validationInvalid);

      for (final badAmount in [
        '-0.00',
        '+100.00',
        146400.0,
        '73200.0',
        '146400.001',
      ]) {
        final raw = validBase()
          ..['money'] = {'amount': badAmount, 'currency': 'RUB'}
          ..['digest'] = 'sha256:${'0' * 64}';
        expectProblem(raw, ProblemCode.moneyScaleInvalid);
      }

      final badJpy = validBase()
        ..['money'] = {'amount': '10.5', 'currency': 'JPY'}
        ..['digest'] = 'sha256:${'0' * 64}';
      expectProblem(badJpy, ProblemCode.moneyScaleInvalid);
    });

    test('rejects tampered digest and spoofed sourceFactRef even with recomputed transport digest', () {
      final badDigest = validBase()..['digest'] = 'sha256:${'0' * 64}';
      expectProblem(badDigest, ProblemCode.validationInvalid);

      final spoofedRef = validBase()..['sourceFactRef'] = 'sha256:${'0' * 64}';
      spoofedRef['digest'] = codec.digest(spoofedRef);
      expectProblem(spoofedRef, ProblemCode.validationInvalid);

      final constructed = AccountingFactV1.fromRaw(spoofedRef);
      expect(constructed.verifySourceFactRef(), isFalse);
      expect(constructed.verifyDigest(codec), isFalse);
    });

    test('routes unknown future schema billium.accounting.fact.v2 to schemaUnsupported', () {
      final raw = validBase()..['schema'] = 'billium.accounting.fact.v2';
      raw['digest'] = codec.digest(raw);
      expectProblem(raw, ProblemCode.schemaUnsupported);
    });
  });
}
