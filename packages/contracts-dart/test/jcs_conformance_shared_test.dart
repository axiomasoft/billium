import 'dart:convert';

import 'package:billium_contracts/billium_contracts.dart';
import 'package:crypto/crypto.dart';
import 'package:test/test.dart';

String _sha256Hex(String canonical) =>
    sha256.convert(utf8.encode(canonical)).toString();

String _bytesHex(String canonical) => [
  for (final byte in utf8.encode(canonical)) byte.toRadixString(16).padLeft(2, '0'),
].join();

void main() {
  const codec = Codec();

  group('RFC 8785 JCS cross-language conformance vectors', () {
    test('JCS-V1: UTF-16 code unit key order (U+1F600 before U+E000 and U+FFE0)', () {
      const input =
          '{"\\uffe0": 1, "\\ue000": 2, "\\ud83d\\ude00": 3, "\\u00e9": 4, "a": 5, "": 6}';
      const expectedCanonical = '{"":6,"a":5,"é":4,"😀":3,"\ue000":2,"￠":1}';
      const expectedHex =
          '7b22223a362c2261223a352c22c3a9223a342c22f09f9880223a332c22ee8080223a322c22efbfa0223a317d';
      const expectedSha =
          '78763af12edfb6b55954ce0b20aa1eb14a072ae61222dcfc1ab60f9adda4659a';

      final canonical = codec.canonicalizeJson(input);
      expect(canonical, expectedCanonical);
      expect(_bytesHex(canonical), expectedHex);
      expect(_sha256Hex(canonical), expectedSha);
    });

    test('JCS-V2: RFC 8785 §3.2.3 sorting example', () {
      const input =
          '{"\\r": "cr", "1": "one", "10": "ten", "9": "nine", "": "empty", "€": "c1", "ö": "o_umlaut", "😀": "grin", "\ue000": "pua"}';
      // U+00F6 ('ö') precedes U+20AC ('€') in UTF-16 code unit order.
      const expectedCanonical =
          '{"":"empty","\\r":"cr","1":"one","10":"ten","9":"nine","ö":"o_umlaut","€":"c1","😀":"grin","\ue000":"pua"}';
      const expectedSha =
          '14c6ebc48c39437e1eb7b0ad08b075a4e840f6c1b6ed0245e73a58898d78fae6';

      final canonical = codec.canonicalizeJson(input);
      expect(canonical, expectedCanonical);
      expect(_sha256Hex(canonical), expectedSha);
    });

    test('JCS-V3: control escaping 0x00..0x1F, cyrillic UTF-8, unescaped slash', () {
      const input =
          '{\n  "cyrillic": "УПД № 5б — НДС 22% (122 000,00 ₽)",\n  "slash": "https:\\/\\/example.invalid\\/api\\/v1\\/seams\\/finbridge",\n  "controls": "\\u0000\\b\\t\\n\\f\\r\\u001F\\"\\\\"\n}';
      const expectedCanonical =
          '{"controls":"\\u0000\\b\\t\\n\\f\\r\\u001f\\"\\\\","cyrillic":"УПД № 5б — НДС 22% (122 000,00 ₽)","slash":"https://example.invalid/api/v1/seams/finbridge"}';

      final canonical = codec.canonicalizeJson(input);
      expect(canonical, expectedCanonical);
    });

    test('JCS-V4: BC-ID-16 rejects non-integer JSON numbers (-0.0, 1.0, 1.5) and normalizes -0', () {
      expect(codec.canonicalizeJson('{"posZero": -0}'), '{"posZero":0}');
      for (final bad in [
        '{"negZeroFloat": -0.0}',
        '{"floatOne": 1.0}',
        '{"frac": 1.5}',
      ]) {
        expect(
          () => codec.canonicalizeJson(bad),
          throwsA(
            isA<ProblemException>().having(
              (e) => e.problem,
              'problem',
              ProblemCode.validationInvalid,
            ),
          ),
        );
      }
    });

    test('JCS-V5: safe int53 boundary ±9007199254740991 and int64 strings', () {
      const input =
          '{"maxSafeInt": 9007199254740991, "minSafeInt": -9007199254740991, "int64MaxMinorStr": "9223372036854775807", "int64MinMinorStr": "-9223372036854775808"}';
      const expectedCanonical =
          '{"int64MaxMinorStr":"9223372036854775807","int64MinMinorStr":"-9223372036854775808","maxSafeInt":9007199254740991,"minSafeInt":-9007199254740991}';
      const expectedSha =
          '01f593351207e77ae535dbb20fa5e902e673fd5c72c6ed6e9513c5f2e87bcbb2';

      final canonical = codec.canonicalizeJson(input);
      expect(canonical, expectedCanonical);
      expect(_sha256Hex(canonical), expectedSha);
    });

    test('JCS-V6: rejects integers outside ±9007199254740991', () {
      for (final bad in [
        '{"unsafePos":9007199254740992}',
        '{"unsafeNeg":-9007199254740992}',
      ]) {
        expect(
          () => codec.canonicalizeJson(bad),
          throwsA(
            isA<ProblemException>().having(
              (e) => e.problem,
              'problem',
              ProblemCode.validationInvalid,
            ),
          ),
        );
      }
    });

    test('JCS-V7: rejects lone UTF-16 surrogates (0xD800..0xDFFF)', () {
      for (final bad in [
        {'badHighSurrogate': String.fromCharCodes([0xD800])},
        {'badLowSurrogate': String.fromCharCodes([0xDEAD])},
        {String.fromCharCodes([0xD83D]): 'unpairedKey'},
      ]) {
        expect(
          () => codec.canonicalize(bad),
          throwsA(
            isA<ProblemException>().having(
              (e) => e.problem,
              'problem',
              ProblemCode.validationInvalid,
            ),
          ),
        );
      }
    });

    test('JCS-V8: empty object {} vs empty list [] structural parity', () {
      const input =
          '{"emptyMap": {}, "emptyList": [], "nested": {"z": [{}], "a": {"k": []}}}';
      const expectedCanonical =
          '{"emptyList":[],"emptyMap":{},"nested":{"a":{"k":[]},"z":[{}]}}';
      const expectedSha =
          '871ace0602b98af139e99c5a5482d402060e7d1660719aa92d5e90283cfcc5b4';

      final canonical = codec.canonicalizeJson(input);
      expect(canonical, expectedCanonical);
      expect(_sha256Hex(canonical), expectedSha);
    });
  });

  group('JCS-FINBRIDGE-SOURCE-FACT-REF-009 & 3-way replay parity', () {
    Map<String, Object?> baseEnvelope({
      String cursorSeq = '10450',
      String specRev = '2026-12',
      String occurredAt = '2026-01-01T08:00:00Z',
      String amount = '146400.00',
    }) => {
      'schema': 'billium.accounting.fact.v1',
      'specRevision': specRev,
      'cursorSeq': cursorSeq,
      'sourceFactRef':
          'sha256:2ff95b1dbbcece1a2d74848e877115ef17993c141f3100dcfa655be45e0f5426',
      'installationRef': 'inst_axioma_cloud_ru1',
      'environment': 'prod',
      'sellerRef': 'seller_axioma_ooo',
      'buyerPartyRef': 'party_01963a80_7c10_7000_8000_aabbccddeeff',
      'billiumLegalDocId': '9007199254741299',
      'contractRef': 'contract_saas_2026_0042',
      'factType': 'invoice.issued',
      'aggregateRef': 'inv_01JEF955K6L7M8N9P0Q1R2S3T4',
      'originalFactRef': null,
      'advancePaymentRefs': <Object?>[],
      'revision': 1,
      'economicDate': '2026-01-01',
      'occurredAt': occurredAt,
      'money': {'amount': amount, 'currency': 'RUB'},
      'settlementChannel': 'none',
      'revenueRecognitionPolicy': 'UPFRONT_ACT_DEFERRED_98_01',
      'servicePeriod': {'startDate': '2026-01-01', 'endDate': '2026-12-31'},
      'taxContext': {
        'taxabilityClass': 'STANDARD_TAXABLE',
        'priceIncludesVat': true,
      },
    };

    test('matches golden sourceFactRef, envelope digest, and economicContentSha256', () {
      const expectedSourceFactRef =
          'sha256:2ff95b1dbbcece1a2d74848e877115ef17993c141f3100dcfa655be45e0f5426';
      const expectedEnvelopeDigest =
          'sha256:2c578f3897ab38b3528e995b437cf62a4b4408a0834882a22dbc82635afa0adf';
      const expectedEconomicSha =
          'sha256:29c6a4a4c247e907b332324bba93007160b16f706e2050267144572c9741ab23';

      final computedSourceRef = AccountingFactV1Digest.computeSourceFactRef(
        aggregateRef: 'inv_01JEF955K6L7M8N9P0Q1R2S3T4',
        environment: 'prod',
        factType: 'invoice.issued',
        installationRef: 'inst_axioma_cloud_ru1',
        revision: 1,
        sellerRef: 'seller_axioma_ooo',
      );
      expect(computedSourceRef, expectedSourceFactRef);

      final raw = baseEnvelope();
      raw['digest'] = codec.digest(raw);
      expect(raw['digest'], expectedEnvelopeDigest);

      final decoded = codec.decode(jsonEncode(raw)) as AccountingFactV1;
      expect(decoded.computeSourceFactRef(), expectedSourceFactRef);
      expect(decoded.computeEconomicContentSha256(), expectedEconomicSha);
      expect(decoded.verifyDigest(codec), isTrue);
    });

    test('cursorSeq redelivery keeps sourceFactRef and economicContentSha256 unchanged', () {
      final redelivered = baseEnvelope(
        cursorSeq: '99012',
        specRev: '2027-01',
        occurredAt: '2026-01-01T08:00:00.000Z',
      );
      redelivered['digest'] = codec.digest(redelivered);

      final decoded = codec.decode(jsonEncode(redelivered)) as AccountingFactV1;
      expect(
        decoded.computeSourceFactRef(),
        'sha256:2ff95b1dbbcece1a2d74848e877115ef17993c141f3100dcfa655be45e0f5426',
      );
      expect(
        decoded.computeEconomicContentSha256(),
        'sha256:29c6a4a4c247e907b332324bba93007160b16f706e2050267144572c9741ab23',
      );
    });

    test('1-kopeck mutation under same sourceFactRef changes economicContentSha256', () {
      final mutated = baseEnvelope(cursorSeq: '99013', amount: '146400.01');
      mutated['digest'] = codec.digest(mutated);

      expect(
        mutated['digest'],
        'sha256:59f17c36dad52d78adacbafdff79bcbcbe3c6e1a4a492fcdd9446bafcf92938a',
      );

      final decoded = codec.decode(jsonEncode(mutated)) as AccountingFactV1;
      expect(
        decoded.computeSourceFactRef(),
        'sha256:2ff95b1dbbcece1a2d74848e877115ef17993c141f3100dcfa655be45e0f5426',
      );
      expect(
        decoded.computeEconomicContentSha256(),
        'sha256:fdc929710f8b0a5c3dc544a7478e90792f51beeab283e72f2a062c7290fc33d8',
      );
    });
  });

  group('MoneyMath.allocate Hamilton largest-remainder conformance', () {
    test('allocates without losing kopecks across equal and weighted ratios', () {
      const math = MoneyMath();
      final total = Money.parse('100.00', 'RUB');
      final parts = math.allocate(total, ['1', '1', '1']);
      expect(parts.map((m) => m.minor.toString()).toList(), [
        '3334',
        '3333',
        '3333',
      ]);
      expect(
        parts.fold(BigInt.zero, (acc, m) => acc + m.minor),
        total.minor,
      );

      final weighted = math.allocate(Money.parse('10.00', 'RUB'), ['1', '2', '3']);
      expect(weighted.map((m) => m.minor.toString()).toList(), [
        '167',
        '333',
        '500',
      ]);
      expect(
        weighted.fold(BigInt.zero, (acc, m) => acc + m.minor),
        BigInt.from(1000),
      );
    });
  });
}
