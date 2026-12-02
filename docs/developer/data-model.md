# Модель данных

Схема — PostgreSQL 19, 151 таблица в восьми потоках миграций модулей: `platform`, `ledger`, `usage`, `rating`,
`schedule`, `documents`, `execution` и `collection`. DDL — `packages/core/database/migrations/<поток>/`, реестр
владения — `ownedTables` в [`specs/modules.json`](../../specs/modules.json). Как менять схему — [migrations.md](migrations.md).

## Общие правила

- Таблицы имеют префикс `billium_`; таблица Laravel `migrations` принадлежит хосту. Каждой таблицей владеет ровно один
  модуль (`TableOwnershipTest`); ссылки на сущности соседей и хоста — текстовые `*_ref`, без записи в чужие таблицы
  (INV-01).
- Область данных — `(installation_ref, seller_ref, environment)`; ledger связывает
  `(installation_ref, seller_ref, environment, billing_account_ref, currency)` составными внешними ключами. Продавец
  берётся из аутентифицированного вызывающего, payload — только селектор (INV-14).
- Денежные поля ledger хранят целые минимальные единицы в `bigint` и код валюты. В JSON `MoneyWire` содержит `amount` и `currency`. Версия таблицы экспонент закрепляется отдельно там, где схема фиксирует условия расчёта. Арифметические проверки используют `numeric`, чтобы промежуточная сумма не переполнилась (INV-09).
  Количества usage — `numeric(33,9)`, плавающей точки нет.
- Статусы — `text` + `CHECK`; внутренние `bigint` identity отделены от стабильных внешних ссылок. Время — UTC
  `timestamptz`. JSON ограничен по размеру и структуре.
- Журналы append-only защищены триггером `billium_append_only()`; неизменяемые поля — триггерами guard. Изменяемые
  головы несут `row_version`.
- Рабочая роль не владеет схемой и не имеет `CREATE`; запись в ledger идёт только через защищённые процедуры
  (см. [locking.md](locking.md#права-рабочей-роли)).

## Ledger

Обязательство задаёт сумму долга. Строки распределения показывают, из какого платежа или клиентского кредита этот долг погашен. В каждой строке заполнен ровно один из `payment_id` и `customer_credit_id`. Для возврата платёж ссылается на исходное списание. Схема ниже показывает основные связи, полный набор составных ключей задан в [миграции таблиц ledger](../../packages/core/database/migrations/ledger/2026_12_01_200001_create_billium_ledger_tables.php).

```mermaid
erDiagram
  billium_settlement_intent ||--|{ billium_settlement_target: plans
  billium_obligation ||--o{ billium_settlement_target: targets
  billium_settlement_intent |o--o{ billium_payment: binds
  billium_obligation ||--o{ billium_adjustment: corrects
  billium_obligation ||--o{ billium_allocation: settles
  billium_payment |o--o{ billium_allocation: funds
  billium_customer_credit |o--o{ billium_allocation: funds
  billium_invoice ||--|{ billium_invoice_line: contains
  billium_obligation ||--o{ billium_invoice_line: bills
  billium_invoice |o--o{ billium_credit_note: corrects
  billium_observed_payment ||--|{ billium_observed_payment_revision: records
  billium_payment ||--o{ billium_payment_revision: applies
  billium_observed_payment_revision ||--o{ billium_ledger_discrepancy: explains
```

| Таблица | Поля и смысл | Защита |
|:--|:--|:--|
| `billium_obligation` | `obligation_ref`, `basis_ref`, `customer_ref`, `component_ref`, `amount_due_minor`, `adjusted_minor`, `allocated_minor`, `credited_minor`, вычисляемый `open_minor`, `terms_digest`, `semantic_digest`, `price_version_ref`, `tax_snapshot_ref`, `currency_exponent_version`, `billed_invoice_id`, политика срока оплаты | UNIQUE basis в продавце и окружении; исходные условия неизменяемы, изменения — отдельной корректировкой; allocated + credited ≤ due + adjusted (INV-09, INV-12) |
| `billium_adjustment` | `adjustment_ref`, `obligation_id`, `kind`, `amount_minor`, `cause_ref`, `revision`, `receipt_ref` | append-only, UNIQUE obligation + revision; процедура атомарно меняет adjusted и ревизию |
| `billium_invoice`, `billium_invoice_line` | снимок и метаданные счёта, subtotal/tax/total, счётчики, ревизия; позиции строк, обязательство, сумма, снимок; nullable `legal_document_ref` | заморозка выставленного и список разрешённых метаданных; строки не меняются после draft; юридический номер выдаёт модуль documents (INV-13) |
| `billium_credit_note` | `credit_note_ref`, nullable `invoice_id`, `obligation_id`, `amount_minor`, `mode`, `reason`, nullable `legal_document_ref`, `receipt_ref` | `open_only` или `reverse_allocations`; ограниченные областью FK; кредит и счётчики — в одной процедуре |
| `billium_customer_credit` | `credit_ref`, `source_ref`, `amount_minor`, `remaining_minor`, ревизия | remaining в [0, amount]; изоляция счёта и валюты |
| `billium_settlement_intent`, `billium_settlement_target` | бизнес-идентичность, `policy_version = pro_rata_open/1`, digest, ревизия, статус (`open`, `applied`, `closed_no_effect`); упорядоченные целевые обязательства | замороженный порядок целей; сумма источника не выбирает произвольное обязательство |
| `billium_settlement_intent_closure` | ожидаемая ревизия, авторизация шага, вид, digest и свидетельство доказательства, причина, квитанция | доказательство отсутствия эффекта в том же корне; допущенный или отправленный эффект запрещает закрытие |
| `billium_payment` | `payment_ref = operationRef`, полномочие, происхождение, операция, вид и исходная операция, счёт, captured/refunded/allocated, применённая ревизия, `financial_hold`, `reallocation_required`, намерение | ограниченная применённая проекция; `reallocation_required = allocated > captured − refunded`; деталь возврата не увеличивает refunded списания |
| `billium_payment_revision` | неизменяемые применённая ревизия, материальный digest, суммы, квитанция | кумулятивные суммы присваиваются; UNIQUE payment + revision (INV-06) |
| `billium_observed_payment`, `billium_observed_payment_revision` | текущий наблюдённый факт и журнал материальных ревизий: requested/authorized/captured/refunded/voided, свидетельство, digest, метаданные провайдера | неотрицательные наблюдённые суммы могут превышать лимиты допуска; наблюдаемый платёж уникален в области продавца, окружения и полномочия по ссылке операции. Ревизия уникальна для этого платежа |
| `billium_allocation` | обязательство, ровно один из payment/customer_credit, намерение, знаковая `amount_minor`, `reverses_id`, причина, политика, квитанция | неизменяемый журнал; полная связанная отмена, UNIQUE отмены; счётчики и квитанция меняются атомарно |
| `billium_allocation_receipt` | идентичность, вид и источник квитанции, семантический digest, версионированное тело | бизнес-повтор под новым ключом возвращает прежнюю квитанцию; другой digest — конфликт (INV-05, INV-08) |
| `billium_ledger_discrepancy`, `billium_discrepancy_event` | digest базы сравнения, ревизии наблюдения, списания и возврата, ожидаемое/фактическое, удержание (`consistent`, `held`); события удержания и разрешения | факты молча не исправляются; разрешение — отдельное событие со свидетельством |
| `billium_observation_park` | наблюдённая ревизия, сообщение inbox, вид и ссылка зависимости, `released_at`/причина | без намерения паркуется распределение, без исходного списания — зависимость возврата; освобождение аудируется |
| `billium_refund_reconcile_progress` | время последней сверки базы возвратов на платёж | ограниченный воркер выбирает сначала непроверенные, затем давно проверенные |
| `billium_observation_owner_binding`, `billium_observed_revision_owner_proof` | привязка наблюдения к владельцу исполнения и доказательство владельца ревизии | наблюдение применяет только владелец исходной операции |

Статусы счёта: `draft`, `issued`, `partially_paid`, `paid`, `uncollectible`, `void`, `discarded`.

### Частичная отмена распределения

Распределённые 100,00 можно уменьшить до 60,00. Для этого команда `ReverseAllocation` с остатком 60,00 пишет полную отмену исходной строки и положительную строку остатка. Сумма журнала становится 60,00. В квитанции поле `remainder_allocation_ref` содержит идентификатор новой строки. Для следующей частичной отмены передайте этот идентификатор, сохранив его целочисленный тип. Полная отмена возвращает в этом поле `null`. Тест последовательно оставляет 60,00, 20,00 и 0,00 и сверяет квитанции при повторе каждой команды. [Проверка отмены по возвращённому идентификатору](../../packages/core/modules/ledger/tests/Commands/AllocationCommandsTest.php)

### Защищённые процедуры

`billium_record_obligation`, `billium_adjust_obligation`, `billium_record_customer_credit`,
`billium_declare_settlement_intent`, `billium_close_settlement_intent_no_effect`; счета — `billium_create_invoice`,
`billium_update_invoice_metadata`, `billium_issue_invoice`, `billium_close_invoice`,
`billium_mark_invoice_uncollectible`; распределения — `billium_allocate`, `billium_reverse_allocation`,
`billium_issue_credit_note`, `billium_reallocate_payment`; наблюдения — `billium_record_observation`,
`billium_project_payment`, `billium_record_refund_detail`, `billium_park_observation`,
`billium_release_observation_park`, `billium_reconcile_refund_basis`. Процедуры владеют проверками области, счёта,
валюты, ёмкости, ревизии и атомарно меняют журнал и счётчики; прямой вызов также берёт блокировки в общем порядке.
Права выдаёт `LedgerPrivileges`: `SELECT` на защищённые таблицы и `EXECUTE` только на публичные процедуры.

### Наблюдения и возвраты

В `billium_observed_payment` и `billium_payment` ключ платежа — `(seller_ref, environment, source_authority, operation_ref)`. Если два исполнителя передали одну `operationRef`, у них будут разные платежи. Укажите `sourceAuthority` в запросе, чтобы выбрать нужный. При смене `sourceLineage` у того же исполнителя партиция требует восстановления. Принятый снимок продолжает историю уже известного платежа. [Изоляция источников](../../packages/core/modules/ledger/tests/Feature/AuthorityScopedPaymentsTest.php) · [Проверка смены lineage](../../packages/core/modules/ledger/tests/Feature/FeedRecoveryTest.php)


Материальный digest отделяет экономическую ревизию от повторной доставки с новым свидетельством. Сверка суммы деталей
возврата с базой списания выполняется задачей после окна согласованности, а не при применении, поэтому порядок
возврат → списание не создаёт ложных расхождений. Контракт чтения — [ledger-queries.md](../contracts/ledger-queries.md).

### Идентичность платежей и источников

Проекции платежей используют `(seller, environment, sourceAuthority, operationRef)` при принятых сменах происхождения.
Новые квитанции наблюдений и деталей возвратов включают URL-кодированные полномочие источника и ссылку операции;
длинные идентичности используют ключ SHA-256. Существующие квитанции сохраняют идентичность при повторе. Детали
возврата разрешаются только к исходному списанию своего полномочия. Сверка возвратов хранит время последнего сравнения
каждого платежа и выбирает сначала давно не сравнивавшиеся, поэтому ограниченные прогоны продвигаются и возвращаются к
изменившимся базам. Повторы по зависимости так же ждут исходное списание своего полномочия; списание другого
полномочия с той же ссылкой не расходует бюджет повторов запаркованного возврата.

`Allocate.paymentRef` и `ReallocatePayment.paymentRef` принимают идентичность источника
`payment:<URL-encoded sourceAuthority>:<URL-encoded paymentRef>`, например `payment:remote-billium:op-1`. Голая ссылка
работает, если подходит ровно один платёж; неоднозначный селектор — `billium.validation.invalid`. Используется
существующее строковое поле v1; wire-поля и строгий декодер не менялись. Идентичность и семантический digest квитанции
перераспределения включают разрешённый источник и сумму возвратов; тело квитанции сохраняет `payment_id`, `payment_ref`
и `source_authority`. Старые квитанции перераспределения повторяются, только если их журнал освобождения однозначно
указывает на выбранный платёж.

### Bootstrap партиций наблюдений

Digest bootstrap партиции покрывает всё пространство имён манифеста (канал, полномочие, происхождение, продавец,
окружение, партиция), курсор и все упорядоченные элементы. `BootstrapPartition::digestOf` требует это пространство имён
третьим аргументом. Пространство имён, операция и ревизия каждого элемента должны совпадать с манифестом, установка — с
вызывающим. Проверка предшествует staging и применяется также к возобновлению, которое дополнительно проверяет lease
retention, количество и курсор. Ограничения базы отклоняют элементы чужих пространств, поздние вставки и продвижение
неполного манифеста. Валидный совпадающий snapshot применяет элементы и принимает свой курсор.

### Источники snapshot

Ledger регистрирует пять ключей `billium.snapshot_sources`, объявленных каталогом событий: `ledger.obligations`,
`ledger.invoices`, `ledger.allocations`, `ledger.payments`, `ledger.discrepancies` (реализация —
`LedgerSnapshotSource`). Источники читают через согласованное read-only подключение, которое передаёт feed, и сохраняют
стабильные идентичности и digest содержимого, историю ревизий observed/applied, привязки счетов, связи журналов и
кредит-нот, неизменяемые квитанции и флаги bootstrap/recovery источника. Используются сохранённые снимки, а не текущие
цены. Платформа удерживает пин нижней границы bootstrap на время передачи и подтверждения; потребители принимают
решения по элементам до подтверждения и повтора хвоста.

## Platform

| Таблицы | Ответственность |
|:--|:--|
| `billium_idempotency_receipt` | UNIQUE продавец/окружение/вид команды/ключ, digest, сохранённый исход (принят/отклонён); конфликт не создаёт эффекта (INV-05) |
| `billium_installation_state`, `billium_financial_session`, `billium_financial_session_event` | поколения развёртывания и подключения, epoch, режимы recovery/active/closing/sealed, переходы и сертификаты |
| `billium_money_commit_log` | append-only `commit_no`, epoch сессии, вид и время; диагностическая история корневых транзакций |
| `billium_module_state`, `billium_module_transitions` | допуск и жизненный цикл модулей; отключение прекращает новые намерения и сохраняет историю |
| `billium_event_contract`, `billium_outbox_event`, `billium_outbox_delivery` | неизменяемые версионированные события; доставка на каждого получателя с claim, backoff и парковкой; явная регистрация каталога |
| `billium_outbox_command`, `billium_outbox_command_delivery` | отдельная полоса внутренних команд |
| `billium_outbox_watermark`, `billium_feed_subscription`, `billium_feed_bootstrap_lease`, `billium_feed_bootstrap_pin_auth` | нижние границы retention, подписки с фильтром и привязкой курсора, пин snapshot/хвоста до подтверждения |
| `billium_feed_partition`, `billium_feed_bootstrap_session`, `billium_feed_bootstrap_item` | партиции наблюдений (канал, полномочие, продавец, происхождение, последовательности, состояние) и staged bootstrap с решением по каждому элементу |
| `billium_feed_observation_root_scope`, `billium_feed_observation_scope_link`, `billium_feed_observation_command`, `billium_feed_command_lease` | области и команды наблюдений, lease команд |
| `billium_inbox_message`, `billium_inbox_conflict` | сырая дедупликация по digest, происхождение и последовательность, охрана и фронтир, парковка и конфликтующие свидетельства (INV-08) |
| `billium_import_batch`, `billium_import_record`, `billium_import_mapping`, `billium_import_receipt` | staging внешнего импорта — см. [external-import-v1.md](../contracts/external-import-v1.md) |
| `billium_authority_route`, `billium_intent_binding` | журнал маршрутизации полномочий — см. [authority-handoff.md](../import/authority-handoff.md) |

Курсор feed — `(tx_id, id)` с горизонтом `pg_snapshot_xmin`, а не identity id или максимальная последовательность.
Утерянный хвост требует нового bootstrap. Очистка outbox учитывает нижнюю границу retention, обязательные подписки и
живые пины bootstrap. Подробно — [outbox и feed](../operations/outbox-feed.md).

## Usage

| Миграция | Таблицы |
|:--|:--|
| `300001` — потоки, метрики и неизменяемые нормализованные факты | `billium_usage_stream`, `billium_usage_metric`, `billium_usage_fact` |
| `300002` — финальность, политики агрегации, головы источников, снимки агрегатов, участники и события | `billium_usage_source_finality_contract`, `billium_usage_aggregation_policy`, `billium_usage_source_head`, `billium_usage_source_completeness`, `billium_usage_aggregate_series_head`, `billium_usage_aggregate_snapshot`, `billium_usage_aggregate_member`, `billium_usage_aggregate_distinct_member`, `billium_usage_aggregate_reproducibility_event`, `billium_usage_aggregate_event` |

Первичный ключ записи факта включает `seller_ref`, `environment`, `source`, `fact_id` и `revision`.
Цепочка начинается с ревизии 1. Коррекция ссылается на предыдущую ревизию и её digest, увеличивает номер
ревизии на единицу и сохраняет метрику, атрибуцию, интервал и группировку. [Проверки цепочки](../../packages/core/modules/usage/tests/Feature/UsageAdmissionTest.php)
Для финальности каждый обязательный источник должен полностью покрывать окно, а его watermark должен достигнуть
конца окна плюс grace из контракта финальности.

Внутренний `UsageQueries::period()` читает эффективные ревизии постранично и не гарантирует окончательный снимок
агрегата. Если между страницами принята коррекция, для её учёта нужен новый проход с начала; окончательность
определяется отдельным протоколом снимков агрегации.

Для удаления идентификаторов участников distinct-агрегата предусмотрена функция
`billium_usage_erase_distinct_members(seller, environment, snapshot_ids)`. Она ограничена 1000 элементами массива за вызов,
обнуляет идентификаторы участников в указанной области и записывает для снимков событие воспроизводимости `erased`;
снимок агрегата и его количество при этом сохраняются. Обычная рабочая роль не может вызвать эту функцию. После удаления повторная
проверка воспроизводимости соответствующего агрегата отклоняется. Удаление исходных фактов согласуется отдельно с
владельцем политики хранения и приватности. [Проверка удаления и воспроизводимости](../../packages/core/modules/usage/tests/Feature/AggregationFreezeTest.php)

## Rating

| Миграция | Таблицы |
|:--|:--|
| `400001` — публикации цен, версии и tiers, условия commitment, налоговые снимки | `billium_rating_price_publication`, `billium_rating_price_version`, `billium_rating_price_tier`, `billium_rating_commitment_term`, `billium_rating_tax_snapshot` |
| `400002` — прогоны, тарифицированные базы и строки, однократная карта проводок, фронтиры источников, события и коррекции | `billium_rating_run`, `billium_rating_rated_basis`, `billium_rating_rated_line`, `billium_rating_booking`, `billium_rating_source_frontier`, `billium_rating_event`, `billium_rating_correction`, `billium_rating_correction_booking` |

`PriceVersion` неизменяема; тарифицированная строка хранит происхождение. `billium_rating_booking` вставляется один раз
на базу, поэтому повтор не создаёт второго обязательства.

## Schedule

| Миграция | Таблицы |
|:--|:--|
| `500001` — компоненты, расчёты, ревизии и периоды | `billium_schedule_component`, `billium_schedule_quote`, `billium_schedule_revision`, `billium_schedule_period` |
| `500002` — графики и их ревизии, появления, поправки и outbox появлений | `billium_schedule_billing_schedule`, `billium_schedule_billing_schedule_revision`, `billium_schedule_billing_occurrence`, `billium_schedule_occurrence_amendment`, `billium_schedule_occurrence_outbox` |
| `500003` — головы и записи коррекций | `billium_schedule_correction_head`, `billium_schedule_billing_correction` |

Денежная идентичность появления — `(seller, component, purpose, interval)`; ревизия графика — только происхождение.
Период хранит точный интервал UTC и исходные локальные границы, часовой пояс и версию tzdb.

## Documents

| Миграция | Таблицы |
|:--|:--|
| `600001` — профили и финализация | `billium_document_profile`, `billium_document_finalization`, `billium_document_finalization_event` |
| `600002` — серии, юридическое выставление и журнал номеров | `billium_document_series`, `billium_document_legal`, `billium_document_number_journal` |
| `600003` — запросы рендера и блобы | `billium_document_render_request`, `billium_document_render_blob` |
| `600004` — коррекции и строки кредит-нот | `billium_document_correction`, `billium_document_credit_note_line` |

Юридический номер выдаётся из серии под блокировкой `DocumentSeries` в той же корневой транзакции, что и выставление
счёта в ledger. Журнал номеров append-only; аннулирование не уменьшает и не переиспользует номера, триггеры защищают
монотонность `next_number` и неизменность снимков. См. [процесс выдачи юридического документа](flows.md#юридический-документ).

## Execution

| Миграция | Таблицы |
|:--|:--|
| `700001` — пространства имён, ревизии мерчантов и возможности, бизнес-привязки, операции, ёмкость, резервы, попытки, факты и свидетельства провайдера, авторизации, отправка и работа с провайдером | `billium_execution_namespace`, `billium_execution_capability_snapshot`, `billium_execution_merchant_revision`, `billium_execution_business_binding`, `billium_execution_operation`, `billium_execution_operation_revision`, `billium_execution_capacity`, `billium_execution_reservation`, `billium_execution_attempt`, `billium_execution_provider_fact`, `billium_execution_discrepancy`, `billium_execution_observation_partition`, `billium_execution_observation_emission`, `billium_execution_authorization`, `billium_execution_reconciliation_run`, `billium_execution_repair_receipt`, `billium_execution_dispatch_work`, `billium_execution_provider_evidence`, `billium_execution_provider_work`, `billium_execution_merchant_lifecycle_event`, `billium_execution_merchant_credential_revision`, `billium_execution_admission_conflict` |
| `700002` — идентичности у провайдера, сертифицированные отсутствия, дочерние идентичности | `billium_execution_provider_identity`, `billium_execution_certified_absence`, `billium_execution_child_identity` |
| `700003` — сверка: привязки, страницы, позиции инвентаря, ревью, повторы и импорт исходных идентичностей | `billium_execution_recon_binding`, `billium_execution_recon_page`, `billium_execution_recon_item`, `billium_execution_recon_review`, `billium_execution_original_replay`, `billium_execution_original_identity_import` |
| `700004` — фискальная граница: политики, намерения, свидетельства, проекции | `billium_fiscal_policy`, `billium_fiscal_intent`, `billium_fiscal_evidence`, `billium_fiscal_projection` |

Операция закрепляет исполнителя, счёт мерчанта и ревизию привязки до сети; идентичность у провайдера сохраняется до
отправки. Пустой lookup не означает отсутствия эффекта — для этого нужен `billium_execution_certified_absence`.

## Collection

| Миграция | Таблицы |
|:--|:--|
| `800001` — привязки согласий и guard, tombstone guard, действия клиента, маршруты возвратов | `billium_collection_consent_binding`, `billium_collection_consent_guard`, `billium_collection_guard_tombstone`, `billium_collection_customer_action`, `billium_collection_refund_route` |
| `800002` — политики dunning, владельцы повторяющихся списаний, кейсы, миграции политик, шаги | `billium_collection_dunning_policy`, `billium_collection_recurring_owner`, `billium_collection_dunning_case`, `billium_collection_case_policy_migration`, `billium_collection_step` |
| `800003` — авторизации, разрешения на отправку, записи без эффекта | `billium_collection_authorization`, `billium_collection_dispatch_permit`, `billium_collection_no_effect` |
| `800004` — очередь работ | `billium_collection_work` |
| `800005` — уведомления, сигналы хоста, ручные вмешательства | `billium_collection_notification`, `billium_collection_host_signal`, `billium_collection_manual_intervention` |

Списание по шагу взыскания идёт только через execution после `authorizeCollection`; см.
[эксплуатацию collection](../operations/collection.md).
