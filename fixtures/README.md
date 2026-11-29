# Фикстуры

Языконезависимый корпус контрактов `billium-contracts` — единственное, что PHP и Dart делят помимо ревизии
спецификации. Векторы прогоняются через адаптеры `conformance/runner/run.py` (см. [conformance/README.md](../conformance/README.md)).

```bash
python3 scripts/spec/lint-vectors.py                 # линт корпуса (слой lint)
python3 scripts/spec/build-golden.py                 # записать golden (слой derived: --check)
python3 conformance/runner/run.py --check-golden     # оракул против golden
```

## Состав

| Путь | Содержимое |
| --- | --- |
| `vectors/<set>/<name>.json` | один вектор; `id` = путь без `.json` |
| `golden/canon/digest/*.txt` | канонические формы и digest, созданные JCS-оракулом |
| `golden/errors/registry.json` | ожидание `codes.registry`, генерируется из `problem-codes.json` |
| `coverage.json` | `{"not_testable": [{"rule", "reason"}]}` — правила, которые вектор кодека проверить не может |
| `integration/` | HTTP-транскрипты, импорт, сценарии интеграции |
| [commercial-modules/](commercial-modules/) | сценарии расписания, потребления и расчёта цен, ожидаемые суммы после восстановления, входы кодека предоплаты |
| `qualification/` | смоделированные фикстуры квалификации провайдера (подлинность callback) |

## Вектор

Валиден по `specs/versions/<версия>/schema/conformance/vector.json`:

```json
{
  "id": "money/scale/parse-error-jpy-extra-fraction",
  "spec_refs": ["BC-MW-03", "BC-MW-07", "REQ-CON-02"],
  "profiles": ["php", "dart"],
  "given": {},
  "script": [{"op": "money.parse", "args": {"wire_text": "{\"amount\":\"1.0\",\"currency\":\"JPY\"}"}}],
  "expect": [{"error": {"code": "billium.money.scale_invalid"}}]
}
```

- `spec_refs` — хотя бы одна ссылка на правило (`BC-*`, REQ или INV); каждая разрешается через `rules.json` ревизии или
  `specs/requirements.json`.
- `profiles`: `php` выполняет весь корпус, `dart` — срез кодеков.
- Шаги `script` — `{op, args}`; в `expect` по элементу на шаг: `{"ok": {…}}` (ключи — подмножество вывода, значения
  равны строго) или `{"error": {"code"}}` (сравнивается код, `detail` — диагностика).
- Вход, где важна лексическая форма (JSON-число или строка), передаётся текстом: `wire_text`, `json_text`.
- `{"golden": "<путь в golden/>"}` в значении поля `ok` — вывод равен байтам golden (один завершающий LF отбрасывается);
  golden `.json` сравнивается как JSON-значение.
- `control: "must-fail"` — контрольный вектор с заведомо неверным ожиданием; если он проходит, прогон красный.

## Операции кодеков

| op | args | вывод `ok` |
| --- | --- | --- |
| `money.parse` | `wire_text` | `{minor, currency}` (`minor` — int64 строкой) |
| `money.format` | `minor`, `currency` | `{wire: {amount, currency}}` |
| `money.add` | `a`, `b` (MoneyWire) | `{wire}` |
| `money.allocate` | `total` (MoneyWire), `ratios` (string[]) | `{parts: [MoneyWire…]}` |
| `money.round` | `value`, `currency`, `mode` | `{wire}` |
| `canon.canonicalize` | `json_text` | `{text}` |
| `canon.digest` | `json_text` | `{digest}` (`sha256:` + hex канонической формы без верхнеуровневого `digest`) |
| `envelope.decode` | `json_text` | `{schema, digest}` |
| `envelope.roundtrip` | `json_text` | `{text}` (каноническая форма после decode → encode) |
| `problem.decode` | `json_text` | `{code, category, retryable, sameKey, receipt}` |
| `codes.registry` | — | `{codes: […]}` в порядке `problem-codes.json` |

Порядок проверок decode: синтаксис JSON → `schema` → поля → суммы. Синтаксическая ошибка, отсутствующая или нестроковая
`schema` и нарушение поля дают `billium.validation.invalid`; `schema` вне ревизии — `billium.schema.unsupported`;
нарушение формы MoneyWire при корректных полях и неверный итог `payment.outcome.v1` — `billium.money.scale_invalid`.
`digest` в команде обязан совпасть с вычисленным. Digest открытого envelope (outcome, admission, receipt, event)
считается по полученному объекту, включая неизвестные необязательные члены.

## Поведенческие операции ledger (только PHP)

PHP-хост поведения поднимает Testbench и PostgreSQL только на первой операции `ledger.*`. Он берёт `DB_HOST`, `DB_PORT`,
`DB_DATABASE` (оканчивается на `_test`), `DB_USERNAME`, `DB_PASSWORD`, `DB_OWNER_USERNAME` и `DB_OWNER_PASSWORD` из
тестового окружения; рабочая роль и роль владельца должны различаться. Нет конфигурации базы или база недоступна —
`error` адаптера. Каждый поведенческий вектор начинается с `ledger.reset` и задаёт
`given.caller: {sellerRef, environment, installationRef, sourceAuthorities: [...]}`. Reset берёт аренду тестовой базы,
один раз мигрирует и очищает таблицы Billium между векторами (`TRUNCATE`, без обёртки в транзакцию). Адаптер — тестовый
хост; денежные записи идут через настоящие защищённые процедуры.

Для прогона рядом с тестами базы:
`php conformance/adapters/php/bin/with-database-lease.php python3 conformance/runner/run.py --adapter php` (так же
делает слой conformance в CI). Родитель резервирует тестовую базу до старта раннера, адаптеры присоединяются к его
живой аренде; ожидание другого набора идёт до 10-секундного срока вектора.

| op | args | вывод `ok` |
| --- | --- | --- |
| `ledger.reset` | — | `{}` |
| `ledger.caller` | `sellerRef`, `environment`, `installationRef`, `sourceAuthorities` | `{}` |
| `ledger.obligation.record` | `commandKey`, `billingAccountRef`, `obligationRef`, `basisRef`, `customerRef`, `componentRef`, `amount` (MoneyWire), `termsDigest`; необязательные ссылки цены, налога и срока | тело ObligationRecorded |
| `ledger.intent.declare` | `commandKey`, `billingAccountRef`, `businessIntentRef`, `currency`, упорядоченные `obligationRefs`, `policyVersion` | тело SettlementIntentDeclared |
| `ledger.credit.record` | `commandKey`, `billingAccountRef`, `creditRef`, `sourceRef`, `amount` | тело CustomerCreditRecorded |
| `ledger.invoice.create` | `commandKey`, `billingAccountRef`, `invoiceRef`, `customerRef`, `lines: [{obligationRef, taxMinor?, snapshot?}]`, `snapshot?` | тело InvoiceReceipt |
| `ledger.invoice.issue` / `.void` / `.metadata` | `commandKey`, `billingAccountRef`, `invoiceRef`; void: `causeRef`; metadata: `updateRef`, `metadata` | тело InvoiceReceipt |
| `ledger.allocate` | `commandKey`, `billingAccountRef`, `allocationRef`, `obligationRef`, `amount`, ровно одно из `paymentRef` / `customerCreditRef`, `cause?` | тело AllocationReceipt |
| `ledger.reverse` | `commandKey`, `billingAccountRef`, `reversalRef`, `allocationRef`, `causeRef`, необязательный `remainder` | тело AllocationReceipt |
| `ledger.credit_note` | `commandKey`, `billingAccountRef`, `creditNoteRef`, `invoiceRef`, `mode`, `lines: [{obligationRef, amount}]`, `reason`, `legalDocumentRef?` | тело AllocationReceipt |
| `ledger.reallocate` | `json_text` (`allocation.reallocate.v1`) | тело AllocationReceipt |
| `ledger.observe` | `json_text` (`payment.observation.v1`) | тело AllocationReceipt и `receiptRef`, `replayed` или код ошибки |
| `ledger.drain` | — | `{drained}` — повторы зависимостей, дошедшие до применения |
| `ledger.reconcile_refunds` | необязательный `after_seconds` | `{discrepancies}` — новые записанные сравнения |
| `ledger.query` | `query`, `selector`; для due — `asOf`, `limit`, необязательный `cursor` | результат `billium.query.v1`; `query: receipt` использует `selector.receiptRef` |
| `ledger.bootstrap` | `action: stage/step/resume`, `bootstrapRef`, `sourceAuthority`, `sourceLineage`, `partitionRef`, `cursorSequence`, `sourceRetentionLeaseRef`, `items`, необязательные `snapshotDigest`, `expectedItemCount` | BootstrapStatus |

Тела корневых команд также содержат `receiptClass`, `receiptId`, `replayed` для проверки неизменности квитанций.
Bootstrap `step` ставит в очередь или продолжает и обрабатывает один элемент в собственном корне; `resume` завершает
оставшиеся, принимает курсор и дренирует хвост.

## Наборы

| Набор | Содержимое |
| --- | --- |
| `money/scale`, `money/bounds`, `money/allocation`, `money/rounding` | разбор и форматирование MoneyWire, int64 и > 2^53, наибольший остаток, HALF_EVEN/HALF_UP |
| `canon/digest` | каноническая форма JCS и digest: порядок ключей по кодовым единицам UTF-16, экранирование, вложенность, исключение `digest`, контрольный вектор |
| `payment/execute` | decode execute, refund, cancel и find (запрос и ответ) с неизвестным членом, отсутствующим полем, суммой-числом и `v2` |
| [payment/authorization](vectors/payment/authorization) | Авторизация средств, захват и освобождение резерва. Статус исполнения показывает доступный остаток и подтверждение проекции. |
| `payment/admission`, `payment/outcome` | decode ответов; аддитивные необязательные члены принимаются |
| `usage/fact` | `usage.fact.v1` и `usage.receipt.v1` |
| `errors/codes` | golden реестра и `problem.decode` каждого кода |
| `compat/pilot` | формы пилота с конкретными значениями |
| `obligation/prepare`, `occurrence/ensure`, `collection/authorize`, `payment/observation`, `query/read`, `event/envelope` | decode остальных envelope ревизии, у каждой закрытой команды — вектор с неизвестным членом |
| `ledger/conservation` (PHP) | частичные оплаты, переплата, перераспределение возврата, предоплаченные кредиты, ничья Гамильтона в бандле, кредит-ноты, замороженные метаданные, повтор квитанций и отказов, изоляция продавцов и счетов |
| `payment/observation/apply-*` (PHP) | дедупликация охраны и ревизий, непрерывная последовательность и восстановление, bootstrap/resume, видимость без намерения, присваивание итогов, удержанная проекция, отложенная база сравнения возвратов |

## Golden

Golden авторитетен и создаётся только `scripts/spec/build-golden.py`: `canon/*` — вендорным оракулом
(`conformance/oracles/jcs`), `errors/registry.json` — из `problem-codes.json`. Golden никогда не перегенерируется из
вывода PHP или Dart и не правится руками; слой `derived` запускает `build-golden.py --check`. Golden контрольного
вектора — digest оракула с изменённой последней hex-цифрой.

Поведенческие денежные ожидания записаны прямо в `expect` и взяты из независимых расчётных примеров: 30.00, затем
кумулятивно 100.00 распределяется как 30.00 + 70.00; 120.00 против 100.00 оставляет 20.00; кредит 50.00 покрывает
20.00 + 30.00; бандл 6667/3333 делит 5000 на 3334/1666, затем 3333/1667. Каждый пример pro-rata сначала проверяет
`money.allocate`. Исключительный пример возврата сохраняет наблюдённые 140.00 и применённые списание 100 / возврат 70,
экспозицию 40 и доступное 0. Ни одно ожидание не скопировано из PHP-адаптера; `conformance/baseline/php.json` пуст.

Правила, которые вектор кодека проверить не может, перечислены в `coverage.json` с причиной.
