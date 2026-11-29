# axiomasoft/billium-core

Корень композиции Billium для Laravel 13. Ядро владеет исполнителем операций, который оборачивает каждое денежное
изменение в одну корневую транзакцию, каталогом модулей и правилами их жизненного цикла, контрактами вызывающего и
полномочий, конфигурацией (`BilliumOptions`), регистрацией наборов схем и doctor-проверкой. Бизнес-модули лежат в
[`modules/`](modules) и подключаются здесь; собственных бизнес-таблиц у ядра нет.

## Точки входа

- `src/BilliumCoreServiceProvider.php`, `src/Laravel/Registrars/BilliumCoreRegistrar.php` — загрузка и связывания.
- `src/Plugins/` — по Packman-плагину на модуль (`PlatformPlugin`, `LedgerPlugin`, `UsagePlugin`, `RatingPlugin`,
  `SchedulePlugin`, `DocumentsPlugin`, `ExecutionPlugin`, `CollectionPlugin`).
- `src/Contracts/Runner/OperationRunner.php` (реализация — `src/Internal/Runner/DatabaseOperationRunner.php`) —
  корневой конвейер: допуск, захват ключа идемпотентности, плановые блокировки (`LockSet`), печать сессии.
- `src/Contracts/Modules/`, `src/Internal/Modules/` — реестр модулей, допуск и предпросмотр переходов.
- `src/Contracts/Runtime/` — вызывающий, допуск финансовой сессии, полномочия, публикация событий.
- `src/Configuration/` — закрытая схема конфигурации; JSON Schema — `resources/schemas/config.schema.json`.
- `src/Database/` — наборы схем модулей (`BilliumSchemaSetProvider`) и `OnlineDdl`.

## Устройство

- `config/billium.php` — конфигурация по умолчанию ([все ключи](../../docs/guide/configuration.md)).
- `database/migrations/<module>/` — потоки миграций по модулям ([миграции](../../docs/developer/migrations.md)).
- `resources/` — сгенерированные `php-api.json`, `error-codes.json`, реестр `modules.json`, схема конфигурации.
- `tests/` — тесты уровня композиции: `Arch` и `Architecture` (границы модулей, владение таблицами), `Feature`,
  `Integration` (композиции модулей), `Drill` (учения восстановления и обновления), `Unit`, `Support`.

Правила корневой транзакции — [транзакции и блокировки](../../docs/developer/locking.md).

## Проверки

```bash
vendor/bin/pest packages/core/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/tests --group=pg
```

[Контракты ядра](src/Contracts) · [Путь денежной команды](../../docs/developer/architecture.md#путь-одной-команды)
