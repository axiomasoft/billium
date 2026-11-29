# Контракт экспорта на стороне источника (`source.export.v1`)

Экспортёр работает в приложении источника. Зафиксируйте границу выгрузки, очистите персональные данные и секреты, посчитайте контрольные суммы. Передайте Billium неизменяемый локальный артефакт или поток вместе с идентичностью источника.

Машиночитаемые требования к полям, контракты профилей и явные решения об отсутствующих свидетельствах версионируются
в [`source-mapping.json`](source-mapping.json) и проверяются так:

```bash
python3 scripts/spec/check-import-contract.py --source-mappings docs/import/source-mapping.json
```

## Разделение ответственности

| Граница | Владелец | Обязанности | Запрещено |
| --- | --- | --- | --- |
| Экспортёр источника | Внешний хост | Работает в процессе хоста с его авторизацией; выгружает историю на явный `exportCutoff`; удаляет персональные данные и секреты; считает канонические JCS `recordsChecksum` и `artifactDigest`; пишет неизменяемый артефакт или поток. | Выдавать сырые учётные данные за денежные полномочия; писать прямо в таблицы Billium; подставлять отсутствующие цены, валюты, даты или идентификаторы провайдера. |
| Читатель и профиль | Billium (`GenericExportReader` + `SourceExportProfile`) | Читает только неизменяемый локальный файл, JSON или не сетевой поток; проверяет cutoff, контрольные суммы, политику очистки и отсутствие учётных данных; нормализует записи во входы `external.import.manifest.v1` и `external.import.v1`, сохраняя исходные идентификаторы и явный `unanchored_evidence`. | Открывать сетевые URL или SQL-подключения к хосту; выдумывать отсутствующие деньги, валюту, цену или факты провайдера; разворачивать изменяемые подписки или неденежные начисления в денежные обязательства. |
| Staging и preview | Billium (`ImportIdentityStore`, `ImportPreviewEvaluator`) | Строит read-only отчёт `external.import.preview.v1` с SHA-256 digest, итогами отдельно по валютам (`authoritativeCurrentBalance: false`) и собственными таблицами staging/сопоставлений. | Превращать исторические суммы в авторитетные балансы без сверки; выдавать второй юридический номер Billium историческому счёту. |

## Конверт артефакта

Каждый артефакт для `GenericExportReader` — объект JSON в UTF-8 по схеме `source.export.v1`:

- **Область и происхождение**: `exportSchema` (`"source.export.v1"`), `profile` (`"generic"`, `"reference-recurring"`
  или `"reference-credits"`), `batchId`, `installationRef`, `environment`, `sellerRef`, `sourceSystem`,
  `sourceInstallation`, `sourceBook`, `sourceExportRevision`.
- **Cutoff и целостность**:
  - `exportCutoff` — время RFC 3339 в UTC (`YYYY-MM-DDTHH:MM:SSZ`); отсутствующий или кривой cutoff отклоняется;
  - `recordCount` — точное число, равное `records.length`;
  - `recordsChecksum` — `sha256:<64-hex>` от канонической сериализации RFC 8785 (JCS) массива `records`;
  - `artifactDigest` (необязателен, но проверяется, если есть) — `sha256:<64-hex>` от канонического объекта
    артефакта без `artifactDigest`.
- **Очистка и барьер учётных данных**:
  - `sanitizationPolicy`: `{"piiRedacted": true, "secretsStripped": true, "policyVersion": "<bounded-ref>"}`;
  - любое поле с учётными данными в любом месте дерева (`apiKey`, `secretKey`, `providerSecret`, `oauthToken`,
    `privateKey`, `password`, `webhookSecret`, `sourceCredential` и т. п.) отклоняет артефакт
    (`export.forbidden_source_credential`). Выгруженный секрет никогда не становится денежным полномочием.
- **Исторические итоги**: `totalsByCurrency` разделяет суммы по `(sellerRef, currency, recordKind)` с
  `authoritativeCurrentBalance: false`. Валюты никогда не складываются.

## Эталонные профили

1. **`GenericExportProfile` (`generic`)** сопоставляет нормализованные записи (`obligation`, `invoice_history`,
   `payment_evidence`, `refund_evidence`, `allocation`, `agreement_reference`, `unanchored_evidence`) строго по
   доказанным свидетельствам.
2. **`RecurringExportProfile` (`reference-recurring`)** — подписки, годовая оплата с периодическими начислениями,
   исторические смены тарифа и счета. Не выводит повторяющиеся списания из текущего состояния подписки и не
   разворачивает начисления в обязательства.
3. **`CreditsExportProfile` (`reference-credits`)** — неденежные кредиты, бонусы, баллы лояльности и награды. Никогда
   не превращает их в денежный баланс, а неденежные единицы — в валюту ISO 4217.

## Стабильность идентичности, роли сторон, версии маппера

- **Каноническая идентичность источника**: `(installationRef, environment, sellerRef, sourceInstallation, sourceBook,
  sourceRecordId, recordKind)`.
- **Метаданные маппера не меняют идентичность**: смена `profileVersion` или `importPolicyVersion`, другой `batchId` или
  переупаковка артефакта оставляют `sourceIdentityDigest`, `payloadDigest` и `sourceFactRef` прежними и никогда не
  переименовывают `sourceBook` или `sourceRecordId`.
- **Роли сторон раздельны**: `subjectRef`, `payerRef`, `actorRef`, `customerRef`, `billingAccountRef` и `sellerRef`
  различаются в `partyRoles` и `originalBusinessRefs`. Клиент, плательщик или исполнитель хоста не смешиваются с
  `sellerRef`.
- **Исходные идентификаторы сохраняются** дословно: id записей, ссылки на договоры, подписки, заказы, счета, платежи,
  `originalIssuer` и `sourceNumber`.

## Отсутствие свидетельств и `unanchored_evidence`

Отсутствие авторитетного свидетельства не заменяется умолчанием (`0`, валюта по умолчанию, текущая цена
тарифа, цена из документа, «сегодня», `captured`, выдуманный id провайдера или второй юридический номер счёта). Все
неполные случаи безопасно уходят в `unanchored_evidence` (с явными `reasonCodes` и `missingEvidence`,
`collectionAllowed: false`) или в `nonfinancial_agreement_reference` (чисто неденежные записи хоста):

| Сценарий | `recordKind` после нормализации | `money` | `reasonCodes` / `missingEvidence` | Взыскание / синтетические обязательства |
| --- | --- | --- | --- | --- |
| Нет цены, валюты, платежа или ссылок провайдера | `unanchored_evidence` | `null` | `import.missing_proven_price_basis` или `import.missing_authoritative_funding_evidence` + точный список полей | Запрещено (0 выдуманных обязательств и списаний) |
| Изменяемая месячная подписка без замороженной цены и периодов | `unanchored_evidence` | `null` | `import.mutable_subscription_without_frozen_occurrences` / `["frozenPriceSnapshot", "provenOccurrences", "money"]` | Запрещено (0 выведенных списаний) |
| Неденежное начисление кредитов хоста (ссылка на право) | `nonfinancial_agreement_reference` | `null` | Неденежное право хранится вне денежных балансов | Запрещено (0 денежного баланса) |
| Баланс кредитов, заявленный как деньги, без валюты ISO и фондирования | `unanchored_evidence` | `null` | `import.nonmonetary_credit_not_money` / `["iso4217_currency", "authoritative_monetary_evidence"]` | Запрещено (0 денежного баланса) |
| Неденежное количество наград (`POINTS`, `STARS`, `TOKENS`, `CREDITS`) | `unanchored_evidence` (или `nonfinancial_agreement_reference` для чистой ссылки) | `null` | `import.noncurrency_reward_not_currency` / `["iso4217_currency", "authoritative_monetary_evidence"]` | Запрещено (никогда не приводится к валюте ISO) |
| Доказанное обязательство после смены текущего тарифа | `proven_obligation` | Замороженные исторические `Money` | Сохраняется точный `frozenPriceSnapshot` (`priceVersionRef`, `currency`, `taxPolicyVersion`); `currentPlanSnapshot` игнорируется | Без перетарификации по текущему тарифу |
| Обязательство только с `currentPlanSnapshot` или `documentDisplayPrice` | `unanchored_evidence` | `null` | `import.current_plan_cannot_anchor_history` / `["frozenPriceSnapshot"]` | Запрещено (нет оплачиваемой `PriceVersion` из текущей цены) |
| Годовая оплата с 12 периодическими начислениями | Одно `proven_obligation` (если доказано) + `nonfinancial_agreement_reference` для начислений | Только годовая оплата (`null` у начислений) | Начисления — только неденежные ссылки | 0 обязательств из 12 начислений |
| Исторический счёт с `originalIssuer` и `sourceNumber` | `proven_invoice_history` | Необязательные исторические `Money` | Сохраняются `originalIssuer` и `sourceNumber`; `legalOwnershipConfirmed: false` остаётся историческим свидетельством | Второй юридический номер Billium не выдаётся |
| Выгруженный секрет или неочищенный артефакт | Артефакт отклоняется до staging | — | `export.forbidden_source_credential` / `export.unsanitized_artifact` | Блокируется |

## Локальные отчёты и внешние входы активации

- **Проверенные локальные свидетельства**:
  - очищенные эталонные фикстуры — `fixtures/integration/import/reference-recurring/` и
    `fixtures/integration/import/reference-credits/`;
  - `ImportPreviewEvaluator::evaluate()` выдаёт канонический отчёт `external.import.preview.v1` с SHA-256 (`digest`),
    `authoritativeCurrentBalance: false` и явной классификацией отсутствующих свидетельств.
- **Отдельные внешние входы активации**: боевые манифесты экспорта, сертификаты заморозки источника
  (`SourceFreezeCertificate`), утверждённые владельцем сопоставления цен и источников, сертификаты активации цели
  (`ActivationCertificate`) поставляют владельцы. Локальные фикстуры и хешированные preview доказывают только
  корректность читателя и не разрешают боевое переключение.
