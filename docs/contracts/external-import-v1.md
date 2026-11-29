# Формат исторической выгрузки

Хост передаёт очищенный файл или поток через `ExternalImportSourceAdapter`. Для каждой записи укажите исходную идентичность и приложите свидетельства цены, платежа или документа. Если доказательств недостаточно, используйте `unanchored_evidence` и укажите, чего именно не хватает. Это позволяет перенести историю без необоснованного начисления. [Порядок импорта](../import/README.md) · [Контракты адаптеров PHP](../../packages/core/modules/platform/src/Contracts/Import)

## Wire-конверты

| Схема | Файл | Режим | Назначение |
| --- | --- | --- | --- |
| `external.import.v1` | `specs/versions/0.2.0/schema/import/external.v1.json` | Закрытый | Одна нормализованная запись импорта с идентичностью источника, ссылками на свидетельства и каноническим `digest`. |
| `external.import.manifest.v1` | `specs/versions/0.2.0/schema/import/manifest.v1.json` | Закрытый | Неизменяемый манифест пакета: область продавца и окружения, `exportCutoff`, `recordsChecksum`, исторические итоги по валютам и `sanitizationPolicy`. |
| `external.import.preview.v1` | `specs/versions/0.2.0/schema/import/preview.v1.json` | Открытый | Типизированный отчёт пробной проверки с классами `ready`, `unanchored_evidence`, `rejected`, `conflict`, `already_applied`. |

Все суммы — `MoneyWire` (`{"amount": "<десятичная строка фиксированного scale>", "currency": "<ISO 4217>"}`).
Для денежных сумм используйте строку. Номер ревизии записи передаётся целым числом.

## Идентичность источника, ревизии и `sourceFactRef`

Id пакетов, имена файлов, ревизии экспорта и `importPolicyVersion` **никогда** не являются экономической идентичностью.

1. **Канонический кортеж идентичности**: `(installationRef, environment, sellerRef, sourceInstallation, sourceBook,
   sourceRecordId, recordKind)`.
   - Канонизируется по RFC 8785 (JCS) и хешируется SHA-256 в `sourceIdentityDigest`.
   - Продавец и окружение входят в основную область уникальности; два продавца с одинаковым `sourceRecordId` строго
     изолированы.
   - `sourceBook` и `sourceRecordId` не переименовываются при обновлении маппера или политики.
2. **Ревизии и digest полезной нагрузки**:
   - тот же `(sourceIdentity, sourceRecordRevision)` и тот же `payloadDigest` → идемпотентный повтор (`duplicate` /
     `already_applied`) с сохранением исходных `mappingRef` и `sourceFactRef`;
   - тот же `(sourceIdentity, sourceRecordRevision)` и другой `payloadDigest` → детерминированный `conflict`
     (карантин; исходная строка неизменна);
   - исторические исправления создают новую, более высокую `sourceRecordRevision` (или новую корректирующую запись со
     ссылкой `originalBusinessRefs.correctionOfRecordId`), а не перезапись на месте.
3. **Стабильный `sourceFactRef`** выводится детерминированно из `(sourceIdentityDigest, sourceRecordRevision)` как
   `import:<sha256>` и не меняется при повторах пакета, переупаковке артефакта и смене `importPolicyVersion`.
4. **Tombstone.** До применения пакет может перейти в `rejected`. После начала применения денежные факты не удаляются.
   Помеченное `tombstoned` сопоставление хранится с `tombstone_reason` и `tombstoned_at`, его нельзя удалить или
   «оживить», и оно блокирует тихую реактивацию той же идентичности.

## Классы нормализованных записей

| `recordKind` | Обязательные свидетельства | Инварианты |
| --- | --- | --- |
| `proven_obligation` | `money` + `frozenPriceSnapshot` | Точная замороженная база цены и налога; валюта совпадает с `frozenPriceSnapshot.currency`. |
| `proven_invoice_history` | `legalDocument` (`originalIssuer`, `sourceNumber`, `legalOwnershipConfirmed`) | Исторический юридический номер сохраняется, второй номер Billium не выдаётся; неподтверждённое юридическое владение остаётся историческим свидетельством. |
| `proven_payment_evidence` | `money` + `fundingRefs` | Исполнение PSP не повторяется; исходная привязка исполнителя и операции сохраняется. |
| `proven_refund_evidence` | `money` + `fundingRefs` (включая `originalOperationRef`) | Направляется строго владельцу исходного списания; частичные возвраты требуют доказанного владельца и ёмкости. |
| `proven_allocation` | `money` | Связывает доказанную историю распределений без удвоения денежных фактов. |
| `nonfinancial_agreement_reference` | `originalBusinessRefs` | Только неденежная корреляция договора или права; денежного баланса не создаёт. |
| `unanchored_evidence` | Явный `missingEvidence` | Хранится и доступен как явно неполный; никогда не становится оплачиваемой версией цены, обязательством или фактом платежа. |

## Отчёт preview (`external.import.preview.v1`)

`ImportPreviewEvaluator::evaluate()` выполняет проверку только на чтение и возвращает:

- **типизированный исход каждой записи**: `ready`; `unanchored_evidence` (непустые `reasonCodes` и `missingEvidence`);
  `rejected` (`rejectionCode`); `conflict` (`existingMappingRef`); `already_applied` (`receiptRef`);
- **итоги по валютам (`totalsByCurrency`)** строго по `(sellerRef, currency, recordKind)`; валюты не складываются;
  каждая строка объявляет `authoritativeCurrentBalance: false` — исторические итоги не становятся текущими балансами
  без сверки;
- **диагностику**: `unexplainedDeltas`, `referencesWithoutEvidence`, `duplicateMappings`, `planPriceMismatches`.

## Проверка выгрузки

Проверьте нормализованные записи и манифест по [схемам импорта](../../specs/versions/0.2.0/schema/import). Положительные и отрицательные примеры находятся в [корпусе импорта](../../fixtures/integration/import/schema). Для решения о применении используйте отчёт preview, сопоставления источника и свидетельства сверки. Последовательность оператора описана в [руководстве по импорту](../import/import-operations.md).
