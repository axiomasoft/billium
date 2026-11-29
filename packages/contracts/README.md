# axiomasoft/billium-contracts

PHP-сторона контрактов Billium v1 (ревизия спецификации `2026-12`): деньги, канонический digest, envelopes и коды
ошибок. Без хранения, без SDK провайдеров и без зависимости от Laravel. PHP — единственный писатель денег; Dart-пакет
`billium_contracts` — клиент того же контракта и делит с этим пакетом только `specs/versions/` и `fixtures/`.

## Публичный API

Всё вне `Internal\` помечено `#[Api]`; после установки пакет не читает ничего вне себя.

| Тип | Назначение |
| --- | --- |
| `Contracts\Codec` | `decode(json): Envelope`, `encode(Envelope)`, `canonicalize(json\|value)`, `digest(json\|value, member)`, `digestOf(Envelope)`, `decodeMoney(json)`, `decodeProblem(json)` |
| `Contracts\MoneyMath`, `MoneyMathFactory::create()` | `add`, `allocate` (наибольший остаток), `round` (`HALF_EVEN`, `HALF_UP`) на целых минимальных единицах |
| `Data\Money`, `Data\Currency` | int64 минимальных единиц и валюта со scale; `Money::parse`, `fromWire`, `toWire`, `amount` |
| `Data\Envelopes\*` | по readonly-классу на envelope ревизии (генерируются), создаются `Codec::decode` |
| `Enums\ProblemCode`, `Enums\RoundingMode` | реестр кодов с категорией, повторяемостью, sameKey и политикой квитанции; режимы округления |
| `Exceptions\ProblemException` | любой отказ: `ProblemCode` и пояснение |
| `Attributes\Api`, `Spi`, `SpiKind` | маркеры API |

`Codec::decode` проверяет по порядку: синтаксис JSON, `schema`, поля, суммы. `digest` в команде обязан совпасть с digest
её канонической формы. Суммы — строки; JSON-число в сумме даёт `billium.money.scale_invalid`; ни одна публичная
сигнатура или свойство не содержит float.

Денежная арифметика — на `brick/money` и `brick/math`: распределение проходит все денежные векторы без float.
`moneyphp/money` не подошёл: он провалил три вектора распределения и распределяет остаток через float.

## Сгенерированные файлы

`resources/` (валюты, схемы, реестр envelope), `src/Enums/ProblemCode.php`, `src/Contracts/SpecRevision.php` и
`src/Data/Envelopes/*.php` генерируются из ревизии спецификации. Руками их не правят:

```bash
python3 scripts/spec/export-php.py          # перегенерировать
python3 scripts/spec/export-php.py --check  # проверка (слой derived)
```

## Проверки

```bash
bash scripts/ci.sh --layer php                          # composer validate, Pint, PHPStan, Rector, Pest
python3 conformance/runner/run.py --adapter php         # корпус векторов
```

Адаптер conformance — `conformance/adapters/php/bin/adapter.php`; он использует только публичный API. Руководство —
[контракты и спецификация](../../docs/developer/contracts-spec.md).
