import 'dart:convert';
import 'dart:io';

import 'package:billium_contracts/billium_contracts.dart';
import 'package:test/test.dart';

void main() {
  final codec = Codec.forRevision('2027-01');
  for (final path in [
    'usage/metric-credit',
    'usage/usage-fact-credit-scale4',
    'rating/price-credit-per-1',
    'rating/price-credit-tiered',
    'capabilities/capabilities-v2',
  ]) {
    test('2027-01 $path', () {
      final file = File('../../fixtures/vectors/revisions/2027-01/$path.json');
      final vector = jsonDecode(file.readAsStringSync()) as Map;
      final wire = vector['script'][0]['args']['json_text'] as String;
      expect(codec.supportedUnits(), contains('credit'));
      expect(
        codec.digestOf(codec.decode(wire)),
        vector['expect'][0]['ok']['digest'],
      );
      for (final revision in ['2026-10', '2026-12']) {
        expect(
          () => Codec.forRevision(revision).decode(wire),
          throwsA(isA<ProblemException>()),
        );
      }
    });
  }
}
