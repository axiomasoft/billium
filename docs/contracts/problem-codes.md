# Индекс problem-кодов Billium

Коды, условия повтора и политика квитанций приведены по [реестру версии 0.2.0](../../specs/versions/0.2.0/problem-codes.json).
Правила обработки описаны в [спецификации ошибок](../../specs/versions/0.2.0/04-errors.md).
Индекс генерируется командой `python3 scripts/spec/build-codes-index.py`; вручную его не редактируют.

| Код | Категория | Повторяемо | Тот же ключ | Receipt | Производитель | Когда | Действие клиента | Основание |
|:--|:--|:--|:--|:--|:--|:--|:--|:--|
| `billium.validation.invalid` | validation | нет | да | none | contracts | нарушена схема или поле envelope | исправить envelope; тот же ключ допустим | REQ-CON-05, REQ-CON-20 |
| `billium.schema.unsupported` | schema | нет | да | none | contracts | неизвестная обязательная схема или major-версия | обновить клиента | REQ-CON-20 |
| `billium.money.scale_invalid` | money | нет | да | none | contracts | строка суммы не по scale валюты, валюта вне currencies.json или JSON number | исправить сумму; тот же ключ допустим | REQ-CON-02 |
| `billium.money.currency_mismatch` | money | нет | да | none | contracts | валюта не совпадает с операцией или obligation | исправить; тот же ключ допустим | REQ-CON-30 |
| `billium.auth.denied` | auth | нет | да | none | platform | caller, seller или environment не совпадают с контекстом или scope partition | не повторять новым ключом | REQ-CON-05, REQ-CON-21, INV-14 |
| `billium.idempotency.conflict` | idempotency | нет | нет | none | platform | тот же ключ с другим digest; тот же business binding у иного seller | найти исходную команду; её receipt не меняется | INV-05, REQ-FAIL-06 |
| `billium.idempotency.in_flight` | idempotency | да | да | none | platform | ключ claim-нут, команда выполняется | повторить тот же envelope позже | INV-05 |
| `billium.key.expired` | key | нет | нет | none | platform | ключ старше горизонта namespace | payment.find.v1; нового эффекта нет | REQ-FAIL-07, REQ-FAIL-16 |
| `billium.recovery.required` | recovery | нет | да | none | platform | restore, clone или пробел retention; источник feed ниже применённой revision или регресс sourceSequence | ждать сверки оператора | REQ-FAIL-15, REQ-FAIL-23, REQ-FAIL-25 |
| `billium.lookup.unavailable` | lookup | да | да | none | execution | lookup неполон (реплика, доступ) | повторить find тем же запросом | REQ-CON-08, REQ-FAIL-08 |
| `billium.refund.capacity_exceeded` | refund | нет | нет | stored | execution | сумма refund больше доступной ёмкости | уменьшить сумму или ждать исходов, новым ключом | INV-10 |
| `billium.operation.not_cancellable` | operation | нет | нет | stored | execution | запрос уже отправлен или исход terminal | ждать исхода; refund отдельно | REQ-CON-07 |
| `billium.observation.parked` | observation | да | да | none | ledger | refund раньше платежа, нет основания или пропуск sourceSequence | дослать зависимость или пропуск; повторная доставка того же eventId | REQ-FAIL-12, REQ-FAIL-13, REQ-CON-27 |
| `billium.observation.conflict` | observation | нет | нет | stored | ledger | та же revision или тот же eventId с другим digest | reconcile или оператор; наблюдение в quarantine | REQ-FAIL-04, REQ-CON-27 |
| `billium.usage.conflict` | usage | нет | нет | none | usage | та же identity и revision факта, иной digest | новая revision факта | REQ-CON-15 |
| `billium.policy.unknown` | policy | нет | нет | stored | ledger | нет policy для денежного эффекта | задать policy | REQ-ACC-23 |
| `billium.invoice.frozen` | invoice | нет | нет | stored | ledger | изменение issued invoice вне allow-list | credit note или void/reissue | INV-13 |
| `billium.allocation.reallocation_required` | allocation | нет | нет | stored | ledger | новая allocation из платежа с reallocation_required после refund | выполнить allocation.reallocate.v1, затем новый ключ | INV-09 |
| `billium.installation.quarantined` | installation | нет | да | none | platform | нет допуска writer WriterAdmission: restore, клон, иная incarnation, lease занят | ждать допуска writer | REQ-FAIL-15, INV-02 |
| `billium.transport.unavailable` | transport | да | да | none | contracts | сервер недоступен или timeout | повторить тот же envelope | REQ-CON-05, INV-04 |
| `billium.allocation.exceeds_open` | allocation | нет | нет | stored | ledger | сумма allocation или credit note больше открытой суммы obligation; уменьшение obligation ниже распределённого | уменьшить сумму или пересмотреть распределения; новый ключ | REQ-CON-20 |
| `billium.allocation.exceeds_available` | allocation | нет | нет | stored | ledger | сумма allocation больше доступного остатка платежа или customer credit | уменьшить сумму или дождаться доступного остатка; новый ключ | REQ-CON-20 |
| `billium.invoice.transition_invalid` | invoice | нет | нет | stored | ledger | команда недопустима в текущем статусе invoice или allocation | выбрать допустимую для текущего статуса команду; новый ключ | REQ-CON-20 |
| `billium.reference.unknown` | reference | да | да | none | ledger | ссылка на obligation, invoice, payment, credit или allocation не найдена в scope seller (чужой seller не раскрывается) | проверить ссылку в scope seller или дождаться зависимости; повторить тем же ключом | REQ-CON-20, INV-14 |
| `billium.capability.unsupported` | capability | нет | да | none | execution | Exact frozen driver/capability/action/account/currency evidence not supported; refuse before admission/effect; no fallback | Inspect the typed refusal and resolve its stated capability, capacity, hold or evidence condition. | REQ-CON-05 |
| `billium.capture.capacity_exceeded` | capture | нет | нет | stored | execution | Capture exceeds locked available authorization | Inspect the typed refusal and resolve its stated capability, capacity, hold or evidence condition. | REQ-CON-05 |
| `billium.authorization.capacity_exceeded` | authorization | нет | нет | stored | execution | Void amount exceeds locked unconsumed authorization | Inspect the typed refusal and resolve its stated capability, capacity, hold or evidence condition. | REQ-CON-05 |
| `billium.operation.financial_hold` | operation | нет | нет | stored | execution | New monetary intent refused under discrepancy hold | Inspect the typed refusal and resolve its stated capability, capacity, hold or evidence condition. | REQ-CON-05 |
| `billium.lookup.ambiguous` | lookup | нет | да | none | execution | Provider evidence cannot identify reliable actual effect; retain unknown and reconcile | Inspect the typed refusal and resolve its stated capability, capacity, hold or evidence condition. | REQ-CON-05 |
| `billium.module.unavailable` | module | нет | да | none | platform | модуль не включён; отказ до custody и денежного эффекта, исторический query может остаться | не создавать новый ключ и не повторять эффект; читать историю там, где она ещё доступна | REQ-CON-05 |
| `billium.auth.unauthenticated` | auth | нет | да | none | platform | credential отсутствует или недействителен, до чтения ресурса и custody | исправить credential; тот же ключ допустим, receipt не сохранён | REQ-CON-21 |
