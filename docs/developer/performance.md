# Производительность

Как Billium держит горячие запросы PostgreSQL быстрыми, что измерено и как это проверить.

Вместо дорогого нагрузочного стенда на миллионы строк в CI проверка запускает `EXPLAIN (FORMAT JSON)` на небольшом
наборе данных нескольких продавцов. Для захвата доставок relay планировщик свободно выбирает способ чтения.
Остальные запросы проверяют доступность индекса с `SET LOCAL enable_seqscan = off`. Тесты Pest проверяют рабочие пути запросов.

## Проверка

```bash
# Pest: индексы, ограниченные выборки, изоляция продавцов, блокировки отправки
docker compose run --rm -u 0:0 toolchain vendor/bin/pest --filter='BillingQueryPaths|HotPathIndex|LookupPlan|OwnerBindingLookup'

# отчёт EXPLAIN (FORMAT JSON) в stdout (в откатываемой транзакции)
docker compose run --rm -u 0:0 toolchain python3 scripts/bench/billing.py --profile acceptance --output -
```

`scripts/bench/billing.py` завершается с кодом `0`, только если все ожидаемые индексы есть в `pg_indexes`, каждый
запрос использует свой индекс без узлов `Seq Scan`, а упорядоченные запросы курсоров и сроков обходятся без `Sort`.

Оба профиля (`acceptance` и `lock-wait`) строят одни и те же планы. Конкуренцию за строки проверяют
тесты `FinancialSessionSealTest` и `FeedCommandLeaseConcurrencyTest`. Запускайте бенчмарк на тестовой базе.
Транзакция откатывает вставленные строки, но значения последовательностей увеличиваются.

## Сводка измерений

PostgreSQL 16.16, локальный TCP. Счётчики по набору тестов — из `pg_stat_statements` (`track = all`) за полный
прогон PostgreSQL-тестов.

| Изменение | Что измерено | До | После |
|:--- |:--- | ---: | ---: |
| Миграции сведены в 29 базовых файлов по модулям вместо 116 (см. [миграции](migrations.md)) | чистая установка всех модулей | ≈ 1030 ms | ≈ 650 ms |
| Права ledger выдаются один раз пакетными запросами к каталогу (`LedgerPrivileges`) | запросов к каталогу при установке ledger | ≈ 60 | 3 |
| `Pdo\Pgsql::ATTR_DISABLE_PREPARES` в подключении (см. [развёртывание](../operations/deployment.md#подключение-к-postgresql)) | 20 тыс. параметризованных `SELECT`, лучшее из 3 | 60,7 мкс/запрос | 30,7 мкс/запрос |
| Корневая попытка открывается `SET TRANSACTION` и одним `SELECT set_config()` для дедлайна, idle-таймаута и области RLS (`DatabaseOperationRunner`, `RlsSessionContext::apply()`) | запросов на корневую попытку; 20 879 попыток в наборе | 4 | 2 (−41 758 round trip) |
| Допуск сессии перепроверяет и читает заблокированную финансовую сессию одним запросом (`Sessions::findIfCurrent()`) | запросов после плана блокировок на допущенный корень | 3 | 2 |
| Удалены 49 уникальных ключей, которые содержат первичный ключ и не обслуживают внешних ключей (ledger, execution, usage) | `INSERT` 100 тыс. строк в копию `billium_allocation_receipt`, медиана из 3 | 4 769 ms | 4 013 ms (−16 %) |
| то же | байт индексов на строку / индексов на 41 таблицу | 477 B / 201 | 324 B / 152 |
| `billium:server:metrics` считает отложенные inbox и отставание outbox по одному разу | `EXPLAIN ANALYZE`, 300 тыс. строк inbox (6 тыс. отложенных), 3 прогона | 69 ms, 3 просмотра inbox | 35 ms, 1 просмотр |
| `ImportReconciler::reconcileBatch` разрешает маппинг ревизий и квитанции пачками по 500 (`ImportReconcileQueryBudgetTest`) | 11 тыс. строк в staging, PostgreSQL 18 | 28 034 запроса, 8,0 s | 6 058 запросов, 3,3 s |

Составные уникальные ключи, на которые ссылаются внешние ключи, остаются: они несут составные FK между продавцами.

Открытые предложения с измерениями — в [предложениях по базе данных](proposals.md).

## Индексы, добавленные по измерениям

У каждого изменения есть тест плана, который без него падает (одно из них — переписанный запрос на существующих
индексах); исключение — проверка повтора внутри функции, её индекс проверяет `scripts/bench/billing.py`. Время —
`EXPLAIN ANALYZE` для одного продавца на PostgreSQL 18 до и после изменения, на синтетических таблицах указанного
объёма.

| Запрос | Объём | До | После | Тест плана |
|:--- |:--- | ---: | ---: |:--- |
| Проверка подтверждения ревизии в `ScheduleQueries::occurrence` | 200 тыс. поправок | 28 ms | 0.05 ms | `OccurrenceAmendmentLookupPlanTest` |
| Проверка владельца при приёме наблюдения (по первичному ключу) | 200 тыс. привязок | 28 ms | 0.07 ms | `ObservationOwnerBindingLookupTest` |
| Возвраты одного списания в статусе платежа | 100 тыс. наблюдаемых платежей | 35 ms | 0.07 ms | `PaymentStatusLookupPlanTest` |
| Нерешённые расхождения списания в `LedgerReader` | 100 тыс. расхождений, 150 тыс. событий | 20 ms | 0.12 ms | `PaymentStatusLookupPlanTest` |
| Основа сверки возвратов в `RefundReconciler::compare` | 250 тыс. наблюдений, 500 тыс. ревизий, 700 тыс. квитанций | 159 ms | 0.15 ms | `RefundReconcileLookupPlanTest` |
| Проверка повтора детали возврата в `billium_record_refund_detail()` | 700 тыс. квитанций | 50 ms | 0.07 ms | `scripts/bench/billing.py` (`ledger.refund_detail_by_digest`) |
| Поиск разобранного элемента инвентаря при ремонте | 1 млн элементов | 75 ms | 0.09 ms | `HotPathIndexTest` |
| Поиск исходной аллокации в `reverseAllocation` (до и после плана блокировок) | 500 тыс. аллокаций | 31 ms | 0.06 ms | `ReverseAllocationLookupPlanTest`, `scripts/bench/billing.py` (`ledger.allocation_by_receipt_ref`) |
| Прежние строки кредит-нот исходного счёта при коррекции | 400 тыс. строк кредит-нот | 28–35 ms | 0.04 ms | `CreditNoteLineLookupPlanTest` |
| Кандидаты на очистку в `cleanupOrphanBlobs` | 500 тыс. рендеров, 10 осиротевших | 34–37 ms | 0.06 ms | `RenderBlobCleanupPlanTest` |
| Дочерние чтения дела в `DunningQueries` и `CollectionInterventionQueries` и tombstone-ы согласий в `ConsentQueries::listTombstones`: сначала ID родителя по публичной ссылке, затем дочерний индекс `(seller_ref, environment, dunning_case_id / consent_guard_id, …)`; без нового индекса | 100 тыс. дел, 300 тыс. шагов, 200 тыс. уведомлений | 24 ms (шаги), 19 ms (уведомление по ключу) | 0.04 ms | `ParentRefLookupPlanTest` |

Намеренно без индекса: `billium_feed_bootstrap_session.new_partition_id` читается только при восстановлении разрывов и
доказательстве bootstrap (9 ms даже на 100 тыс. сессий). Внешние ключи таблиц «только добавление» по умолчанию не
индексируются: родительские строки не удаляются, и такой индекс обслуживал бы только join. Добавляйте индекс только
под измеренный горячий путь.

## Горячие индексы

| Область | Таблица | Индекс | Ключ / условие | Какой запрос защищает |
|:--- |:--- |:--- |:--- |:--- |
| Ledger | `billium_obligation` | `billium_obligation_account_due_idx` | `(installation_ref, seller_ref, environment, billing_account_ref, status, due_at, id) WHERE status = 'open' AND due_at IS NOT NULL` | Пагинация `dueObligations` по аккаунту |
| Ledger | `billium_obligation` | `billium_obligation_due_idx` | `(seller_ref, environment, status, due_at, id) WHERE due_at IS NOT NULL` | Просроченные обязательства продавца |
| Ledger | `billium_payment` | `billium_payment_ref_idx` | `(installation_ref, seller_ref, environment, payment_ref)` | Статус платежа и авторизация возврата |
| Ledger | `billium_observed_payment` | `billium_observed_payment_refund_original_idx` | `(seller_ref, environment, source_authority, original_ref) WHERE original_ref IS NOT NULL` | Возвраты одного списания: статус платежа, сверка возвратов, импорт |
| Ledger | `billium_ledger_discrepancy` | `billium_ledger_discrepancy_observed_idx` | `(seller_ref, environment, observed_payment_id)` | Нерешённые расхождения списания и его возвратов в статусе платежа |
| Ledger | `billium_discrepancy_event` | `billium_discrepancy_event_discrepancy_idx` | `(discrepancy_id, kind)` | Проверка решения в статусе платежа и сверке возвратов |
| Ledger | `billium_allocation_receipt` | `billium_allocation_receipt_digest_idx` | `(seller_ref, environment, semantic_digest)` | Проверка повтора детали возврата, основа сверки возвратов, статус платежа, квитанции checkpoint |
| Documents | `billium_document_credit_note_line` | `billium_document_credit_note_line_original_idx` | `(seller_ref, environment, original_legal_document_id)` | Прежние кредиты исходного счёта при коррекции документа |
| Documents | `billium_document_render_blob` | `billium_document_render_blob_cleanup_idx` | `(seller_ref, environment, id) WHERE status IN ('orphaned', 'deleting')` | Очистка осиротевших рендеров в `cleanupOrphanBlobs` |
| Execution | `billium_execution_recon_item` | `billium_execution_recon_item_review_idx` | `(review_ref) WHERE review_ref IS NOT NULL` | Поиск разобранного элемента инвентаря при ручном ремонте |
| Ledger | `billium_allocation` | `billium_allocation_obligation_idx` | `(seller_ref, environment, obligation_id, id)` | Аллокации обязательства в детерминированном порядке |
| Ledger | `billium_allocation` | `billium_allocation_receipt_ref_idx` | `(seller_ref, environment, receipt_ref)` | Поиск исходной аллокации по публичной ссылке в `reverseAllocation` |
| Idempotency | `billium_idempotency_receipt` | `billium_idempotency_receipt_scope_key` | `UNIQUE (environment, seller_ref, command_kind, command_key)` | Повтор команды и проверка конфликта |
| Idempotency | `billium_idempotency_receipt` | `billium_idempotency_opaque_receipt_scope` | `(financial_scope, result->>'class', result#>>'{body,receiptRef}', created_at, id) WHERE outcome = 'accepted' AND financial_scope IS NOT NULL` | Поиск квитанции без просмотра отклонённых строк |
| Outbox | `billium_outbox_event` | `billium_outbox_event_scope_cursor` / `billium_outbox_event_seller_cursor` | `((source_scope::jsonb), tx_id, id)` and `(seller_ref, environment, tx_id, id)` | Пагинация feed по продавцу/области в порядке `(tx_id, id)` без `Sort` |
| Outbox | `billium_outbox_delivery` | `billium_outbox_delivery_due` | `(available_at, id) WHERE status IN ('pending', 'in_flight')` | Claim relay с `SKIP LOCKED` мимо отложенных и доставленных |
| Outbox | `billium_outbox_delivery` | `billium_outbox_delivery_open_event` | `(event_id) WHERE status <> 'delivered'` | Проверка открытых доставок при очистке без просмотра доставленных |
| Inbox | `billium_inbox_message` | `billium_inbox_message_pending_op_idx` | `(seller_ref, environment, channel, source_authority, operation_ref, payload->>'installationRef', operation_revision DESC, id DESC) WHERE status IN ('ready', 'parked_gap', 'parked_dependency')` | Поиск ожидающего наблюдения последней ревизии |
| Ledger | `billium_observation_owner_binding` | `billium_observation_owner_binding_pkey` | `operation_key = sha256(jsonb_build_array(seller_ref, environment, source_authority, operation_ref))` | Проверка владельца при приёме наблюдения, разборе парковки и чтении checkpoint (`ObservationOwnership::bindingKey`) |
| Execution | `billium_execution_dispatch_work` | `billium_execution_dispatch_work_lookup` | `(installation_ref, seller_ref, environment, state, due_at, id)` | Выборка наступившей работы отправки |
| Execution | `billium_execution_provider_work` | `billium_execution_provider_work_lookup` | `(installation_ref, seller_ref, environment, state, due_at, id)` | Выборка наступившей работы reducer-а |
| Execution | `billium_execution_attempt` | `billium_execution_provider_reference` | `UNIQUE (installation_ref, environment, provider_id, merchant_account_ref, provider_reference)` | Корреляция callback-ов и поиска провайдера |
| Execution | `billium_execution_business_binding` | `billium_execution_business_identity_digest_unique` | `UNIQUE (business_identity_digest)` | Поиск бизнес-идентичности |
| Execution | `billium_execution_operation` | `billium_execution_operation_root_idx` | `(installation_ref, seller_ref, environment, intent_owner_namespace, root_operation_ref)` | Чтение дерева корневой и дочерних операций |
| Schedule | `billium_schedule_occurrence_amendment` | `billium_schedule_occurrence_amendment_lookup` | `(seller_ref, environment, occurrence_ref, schedule_revision)` | Проверка подтверждения ревизии в `ScheduleQueries::occurrence` |
| Collection | `billium_collection_work` | `billium_collection_work_due_idx` | `(seller_ref, status, next_attempt_at, step_id) WHERE next_attempt_at IS NOT NULL` | Планирование наступивших шагов collection |

## Ограниченные выборки и курсоры

Очереди, feed и списки используют явные лимиты и стабильные keyset-курсоры вместо `OFFSET`:

- **`LedgerQueries::dueObligations`** — курсор `(due_at, id)` с `LIMIT (limit + 1)` для определения `nextCursor`
  по индексу `billium_obligation_account_due_idx`; страница в пределах одного billing account, `limit` ≤ 1000.
- **`OutboxRelay::claim`** — `1 <= limit <= 1000`, фильтр `available_at <= statement_timestamp()` (стабильные часы,
  PostgreSQL останавливается на первой отложенной строке), блокирует только ограниченную пачку
  `FOR UPDATE OF d SKIP LOCKED`.
- **`EventFeedReader::read`** — идёт по `(tx_id, id)` в порядке индекса до `pg_snapshot_xmin(pg_current_snapshot())`
  с явным `LIMIT`, без просмотра чужих продавцов и без внешних `Sort`.
- **`OutboxPruner::prune`** — удаляет безопасные префиксы пачками не больше 1000 строк на транзакцию.
- **Наступившая работа execution и collection** — `ORDER BY due_at, id LIMIT N` (или
  `ORDER BY next_attempt_at, step_id LIMIT N`).
- **`ImportReconciler::reconcileBatch`** — пачки по 500 (см. таблицу выше). Оставшийся построчный вызов
  `ImportMonetaryPort::findObservationOutcome` сохранён: порт принимает одну операцию, а добавление пакетного метода
  сломало бы все реализации SPI; это офлайн-шаг оператора. Размер пачки задаётся при экспорте — слишком большой перенос
  нужно резать на несколько пачек там.

## Изоляция и конкуренция при отправке

- **Нет утечек между продавцами.** Индексы обслуживают условия поиска по области или родительской записи. Сервисы запросов проверяют аутентифицированный `CallerContext` до разрешения
  селекторов (`billium.auth.denied` или `billium.reference.unknown`).
- **Отправка не обновляет `billium_installation_state`.** `AttemptWorker::dispatch` читает полномочия активной
  сессии и отсекает исполнение CAS-ом по `billium_execution_attempt` и `billium_financial_session`; глобальная
  однострочная блокировка между воркерами не возникает.
