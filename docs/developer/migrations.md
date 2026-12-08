# Миграции схемы

## Устройство

Каждый модуль хранит SQL в PHP-миграциях своего каталога внутри [database/migrations](../../packages/core/database/migrations). Для применения DDL хост запускает команду Packman от роли владельца схемы.

```bash
php artisan packman:schema:migrate --scope=central --database=billium_owner --modules --force
php artisan billium:event-contracts:register --database=billium_owner
php artisan billium:installation:init
```

Опция `--modules` включает модульные наборы среди зарегистрированных схем. Плагин platform объявляет семь потоков через `BilliumSchemaSetProvider` — platform, ledger, usage, schedule, rating, documents и collection. Поток execution отдельно предоставляет `ExecutionPlugin` через `ExecutionSchemaSetProvider`. Поэтому при включённой platform таблицы ряда выключенных модулей могут уже существовать. Активация определяет доступность сервисов, а выключение сохраняет историю. [Общие наборы](../../packages/core/src/Database/BilliumSchemaSetProvider.php) · [Набор execution](../../packages/core/src/Database/ExecutionSchemaSetProvider.php) · [Активация модулей](modules.md)

29 базовых миграций рассчитаны на пустую схему. Порядок перехода с дорелизной базы описан в [руководстве по установке](../guide/installation.md). Для обновления базы с квитанциями предусмотрены [отдельные этапы выкладки](../operations/deployment.md).

| Поток | Базовые миграции | Базовая версия схемы |
|:--|:--|--:|
| platform | `100001_create_billium_platform_core`, `100002_create_billium_feed_inbox_and_event_protocol`, `100003_create_billium_import_staging`, `100004_create_billium_authority_routing` | 4 |
| ledger | `200001_create_billium_ledger_tables`, `200002_create_billium_ledger_guards`, `200003_create_billium_ledger_invoice_routines`, `200004_create_billium_ledger_allocation_routines`, `200005_create_billium_ledger_observation_routines` | 5 |
| usage | `300001_create_billium_usage_evidence`, `300002_create_billium_usage_aggregation` | 2 |
| rating | `400001_create_billium_rating_pricing`, `400002_create_billium_rating_runs_and_bookings` | 2 |
| schedule | `500001_create_billium_schedule_periods`, `500002_create_billium_schedule_occurrences`, `500003_create_billium_schedule_billing_corrections` | 3 |
| documents | `600001_create_billium_documents_profiles_and_finalization`, `600002_create_billium_documents_series_and_legal_issue`, `600003_create_billium_documents_rendering`, `600004_create_billium_documents_corrections` | 4 |
| execution | `700001_create_billium_execution_runtime`, `700002_create_billium_execution_provider_provenance`, `700003_create_billium_execution_reconciliation`, `700004_create_billium_fiscal_tables` | 4 |
| collection | `800001_create_billium_collection_consent`, `800002_create_billium_collection_policies_and_cases`, `800003_create_billium_collection_authorization`, `800004_create_billium_collection_work`, `800005_create_billium_collection_notifications_signals_and_interventions` | 5 |

Имена базовых файлов начинаются с `2026_12_01_`. По имени найдите DDL в [каталоге миграций](../../packages/core/database/migrations). Для ledger права на защищённые таблицы и функции описывает `LedgerPrivileges`. Раздельные роли владельца и приложения позволяют проверить, что изменение SQL сохраняет штатный путь записи.

## Реестр миграций

`specs/modules.json` (копия — `packages/core/resources/modules.json`, генерирует `scripts/spec/export-modules.py`)
для каждого модуля хранит `migrationStream`, `currentSchemaVersion`, диапазоны чтения и записи схемы,
`migrationIdentities` (`id` — имя файла, `version`, `checksum` SHA-256 байтов файла) и `ownedTables`.
`scripts/spec/check-module-compatibility.py` проверяет, что:

- файлы потока совпадают с `migrationIdentities`, а checksum — с байтами файла;
- таблицы, которые создают миграции потока, совпадают с `ownedTables`;
- нет каталогов миграций без модуля и модулей без каталога.

При загрузке `ModuleCatalog::check` сравнивает установленные версии схемы с диапазонами: неприменённая миграция даёт
`module.migration_unapplied`, версия вне диапазона чтения — `module.schema_read_unsupported`, вне диапазона записи —
`module.schema_write_unsupported`. Такие находки закрывают readiness.

## Как добавить изменение схемы

Опубликованная миграция больше не меняется: начиная с 0.1.0 изменения — только новыми файлами в потоке модуля.

1. Создайте `packages/core/database/migrations/<module>/<дата>_<номер>_<описание>.php` с docblock и `up()`. Таблица —
   с префиксом `billium_`, владелец — ровно один модуль.
2. Расширяйте совместимо (expand → migrate → contract): новые колонки nullable или с дефолтом, новые ограничения —
   `NOT VALID` с отдельной миграцией `VALIDATE CONSTRAINT`, новый статус пишется только после того, как читатель и
   `CHECK` его понимают. Окно N/N−1: старый код должен читать расширенную схему.
3. Индекс на существующей таблице — через `Billium\Core\Database\OnlineDdl::createIndexConcurrently()` в миграции с
   `$withinTransaction = false`. Метод строит индекс `CONCURRENTLY` под собственным `lock_timeout`, повторяет попытку
   при `55P03` с экспоненциальной задержкой и пересоздаёт невалидный индекс, оставшийся после сбоя.
4. Выдайте права рабочей роли (`RuntimeGrants::grant()`), не больше необходимого; для защищённых таблиц ledger —
   только `SELECT`, изменения — через процедуры `SECURITY DEFINER`.
5. Обновите `specs/modules.json`: `ownedTables`, `migrationIdentities` (с checksum), `currentSchemaVersion` и диапазоны;
   затем `python3 scripts/spec/export-modules.py` и `python3 scripts/spec/check-module-compatibility.py`.
6. Добавьте тест схемы (`tests/Schema`) и, если меняется денежный путь, конкурентный тест на PostgreSQL. Учения
   смешанных версий — `packages/core/tests/Drill/RollingUpgradeTest.php`.

Packman с `--modules` держит внешнюю транзакцию для всего запуска. Для переноса данных с коммитом между порциями запускайте подготовительные миграции platform отдельно. Проверку ограничений на существующих таблицах выполняйте после коммита миграции, добавившей ограничения.

## Проверки

```bash
python3 scripts/spec/check-module-compatibility.py
php scripts/db/prepare-worker-template.php          # шаблонная база для параллельных тестов
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/tests/Schema --group=pg
```

Измерения установки и запросов — [производительность](performance.md); модель данных — [data-model.md](data-model.md).
