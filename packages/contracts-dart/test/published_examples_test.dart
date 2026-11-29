import 'dart:io';

import 'package:billium_contracts/billium_contracts.dart';
import 'package:test/test.dart';

void main() {
  final examples = Directory('../../docs/contracts/examples')
      .listSync(recursive: true)
      .whereType<File>()
      .where((file) => file.path.endsWith('.json'))
      .toList();
  test('publishes JSON examples', () => expect(examples, isNotEmpty));

  for (final file in examples) {
    test('published envelope and its digest: ${file.path}', () {
      const codec = Codec();
      final json = file.readAsStringSync();
      final envelope = codec.decode(json);
      final digest = envelope.raw['digest'] ?? envelope.raw['contentDigest'];

      expect(digest, codec.digestOf(envelope));
      expect(codec.encode(envelope), codec.canonicalizeJson(json));
    });
  }
}
