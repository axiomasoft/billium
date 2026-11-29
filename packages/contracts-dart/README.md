# billium_contracts

Dart-клиент контрактов Billium v1 (ревизия спецификации `2026-12`): деньги, канонический digest, envelopes и коды
ошибок. Dart собирает команды и читает исходы, но никогда не пишет денежное состояние. С PHP-пакетом
`axiomasoft/billium-contracts` пакет делит только `specs/versions/` и `fixtures/`. `publish_to: none`; только Dart VM
(dart2js не поддерживается).

Руководство пользователя — [контракты для Dart](../../docs/guide/sdk-dart.md).

## Публичный API

Импортируйте `package:billium_contracts/billium_contracts.dart`; всё в `lib/src/` — внутреннее.

| Тип | Назначение |
| --- | --- |
| `Codec` | `decode(json): Envelope`, `encode(Envelope)`, `canonicalizeJson(json)`, `canonicalize(value)`, `digestJson(json)`, `digest(value, member:)`, `digestOf(Envelope)`, `decodeMoney(json)`, `decodeProblem(json)` |
| `MoneyMath` | `add`, `allocate` (наибольший остаток), `round` (`halfEven`, `halfUp`) на `BigInt` |
| `Money`, `Currency` | `BigInt minor` в пределах int64 и валюта со scale; `Money.parse`, `fromWire`, `toWire`, `amount` |
| `ExecutePayment`, `PaymentOutcome`, … | по классу на envelope ревизии (генерируются), создаются `Codec.decode` |
| `ProblemCode`, `RoundingMode` | реестр кодов и режимы округления |
| `ProblemException` | любой отказ: `ProblemCode` и пояснение |

`double` в `lib/` не встречается; `int` несёт только `revision` и `routingEpoch` (в пределах `[0, 2^53 - 1]`). SHA-256 —
из `package:crypto`, единственной зависимости; строки RFC 8785 сериализует `lib/src/jcs.dart`, потому что `jsonEncode`
экранирует иначе.

## Сгенерированные файлы

`lib/src/generated/*.g.dart` генерируются из ревизии и помечены `// dart format off`:

```bash
python3 scripts/spec/export-dart.py          # перегенерировать
python3 scripts/spec/export-dart.py --check  # проверка (слой derived)
```

## Проверки

```bash
bash scripts/ci.sh --layer dart                         # pub get, format, analyze --fatal-infos, test
python3 conformance/runner/run.py --adapter dart        # корпус векторов
```

Адаптер conformance — `conformance/adapters/dart/bin/adapter.dart`, отдельный пакет с path-зависимостью на этот; он
импортирует только публичную библиотеку.
