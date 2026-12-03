# Экспорт платежей и распределений в учётную систему

Один платёж может погасить несколько обязательств. При экспорте в учётную систему передайте один факт поступления денег и отдельные факты распределения. Иначе две строки погашения долга превратятся в учёте в два поступления.

Модуль platform предоставляет `AccountingMapper`. На входе — аутентифицированная запись источника, на выходе — факты со стабильными идентификаторами или результат карантина. Юридические документы для этого преобразования не требуются. [Интерфейс маппера](../../packages/core/modules/platform/src/Contracts/Accounting/AccountingMapper.php)

## Категории фактов

Факты строго разделяют реальное движение денег, ограниченную дебиторку ledger, неденежные распределения и неденежные
экспозиции расхождений:

| Категория (`AccountingFactCategory`) | Виды (`AccountingFactKind`) | Авторитетный вход | Защита от двойного счёта |
| --- | --- | --- | --- |
| `cash_in` | `payment.captured` | Подтверждённый эффект capture у провайдера (`providerAccountRef` + `providerEffectRef`) | Один факт на уникальный эффект провайдера; не умножается на распределения и повторы. |
| `cash_out` | `refund.succeeded` | Подтверждённый эффект возврата у провайдера, включая исключительные переплаты возврата | Никогда не выводится из ограниченного `refundedTotal` или событий распределения; unknown, pending, failed, нулевые и неоднозначные агрегаты дают ноль подтверждённых денежных фактов. |
| `receivable` | `invoice.issued`, `credit_note.issued`, `write_off.recorded` | Только ограниченные проекции ledger (`bounded !== false`, `projectionState !== 'held_inconsistent'`) | Исправления, кредит-ноты и списания ссылаются на исходный факт через `originalFactRef`. |
| `noncash_allocation` | `allocation.applied`, `allocation.reversed` | Квитанции распределений и их отмен в ledger | Строго неденежные; несколько распределений одного capture дают один `cash_in` и отдельные `noncash_allocation`. |
| `noncash_exposure` | `exposure.over_refund`, `exposure.over_capture`, `exposure.discrepancy` | Полная база расхождения с идентичностями, ревизиями и digest вкладывающих эффектов | Связаны через `linkedCashFactRefs` и `originalFactRef`; повторно как исходящие деньги (`cash_out`) не считаются. |

Все суммы — целые минимальные единицы (`Money`) и канонические десятичные строки в основных единицах
(`Money::amount()`). Плавающая точка в контракте запрещена.

## Стабильная идентичность `sourceFactRef`

`sourceFactRef` идентифицирует экономический эффект, а не попытку доставки, id строки outbox, число callback или
ревизию агрегата:

Базу идентичности кодек хеширует по канонической форме. Маппер формирует строку вида `fact:<вид>:<32 hex>` из вида факта и первых 32 шестнадцатеричных символов хеша. Сохраняйте полученную ссылку целиком. [Построение идентификатора](../../packages/core/modules/platform/src/Internal/Accounting/AccountingFactSupport.php)

1. **Деньги (`cash_in`, `cash_out`)** — канонический SHA-256 от `(sellerRef, environment, factKind,
   providerAccountRef, providerEffectRef)`. Не зависит от `deliveryAttemptRef`, `aggregateRevision` и числа
   распределений. Повторные callback или lookup одного эффекта дают тот же `sourceFactRef`. Два разных подтверждённых
   возврата (например, `70 + 70` по capture `100`) дают два разных `cash_out` на сумму `140`.
2. **Неденежная экспозиция (`noncash_exposure`)** — канонический SHA-256 от `(sellerRef, environment, factKind,
   rootOperationRef, reason, currency, exposureMinor, sorted(contributingEffects))`. Вкладывающие эффекты (`effectRef`,
   `revision`, `digest`) сортируются до хеширования, поэтому любая перестановка повторов даёт тот же `sourceFactRef`.
   Связи с денежными фактами — `linkedCashFactRefs`, с родителем — `originalFactRef`, без удвоения сумм.
3. **Дебиторка и неденежные распределения (`receivable`, `noncash_allocation`)** — канонический SHA-256 от
   `(sellerRef, environment, factKind, economicEffectRef)`. Отмены, кредит-ноты, списания и замены создают новый факт,
   связанный с предшественником через `originalFactRef`; повтор существующего факта нового id не создаёт.

## Доставка и применение факта

Адаптер получает экспортную запись с идентичностью факта. Счета бухгалтерского учёта и проводки выбирает принимающая система. Допустим, один платёж в 100,00 погасил два обязательства на 60,00 и 40,00. В отчёте о поступлениях будет один денежный факт на 100,00. Два распределения объясняют, какие долги погашены. После сбоя доставки у одного из этих фактов могут быть две попытки передачи и одна запись о применении.

За обмен отвечает [контракт получателя](../../packages/core/modules/platform/src/Contracts/Accounting/AccountingConsumer.php).

Встроенный `AccountingFactMapper::toFinBridge()` удаляет из верхнего уровня метаданных заданные поля счетов и проводок,
в том числе `debitAccount`, `creditAccount` и `journalLines`. Фильтр сопоставляет точные имена с учётом регистра и не
обрабатывает вложенные поля. Выбор счетов остаётся за получателем.

1. `acknowledgeDelivery()` подтверждает доставку пары `sourceFactRef` и `deliveryAttemptRef`. У одного факта может быть несколько доставок.
2. `apply()` применяет экономический эффект по `sourceFactRef`. Повтор возвращает квитанцию с `replayed = true`. Если бухгалтерская система временно недоступна, обработчик может вернуться к доставке после фиксации платежа в Billium.

## Карантин неподдерживаемой схемы

Если `AccountingMapper::map()` встречает незарегистрированную `AccountingSourceRecord::$schemaVersion`:

1. Возвращается `AccountingMappingStatus::QuarantinedUnsupportedSchema` с `QuarantinedFactRecord`, детерминированным
   `quarantineRef` и нетронутой исходной записью.
2. Потребитель сохраняет запись через `AccountingConsumer::quarantine()`, ничего не теряя.
3. После явной регистрации новой входной схемы (`AccountingMapper::withAdditionalInputSchemas()`) повтор карантинных
   записей сопоставляет и применяет их ровно один раз.

## Расширение

`AccountingExportExtension` расширяет Billium только через outbox, маппер источника и независимую границу потребителя.
Расширение согласует наличие возможности `AccountingMapper` и версию формата, которую объявил получатель,
отклоняет неподдерживаемые версии кодом `billium.schema.unsupported`, хранит только собственное состояние доставки и
backpressure и никогда не меняет финансовые миграции ядра и владение записью.

Проверить обработку нескольких возвратов и экспозиции при переплате можно по [примеру учётных фактов](../../fixtures/vectors/accounting/facts-and-exposure.json) и [тестам исключительных эффектов](../../packages/core/tests/Documents/AccountingExceptionalEffectsTest.php).
