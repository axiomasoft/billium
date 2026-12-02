# axiomasoft/billium-execution

Журнал исполнения платежей: квалифицированная отправка провайдеру, авторизация, списание, отмена авторизации, возвраты, охрана callback-ов, сверка и восстановление. Адаптеры провайдеров подключаются через `PaymentDriver`.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [RootPaymentCommands](src/Contracts/RootPaymentCommands.php) — корневые платёжные команды
- `Contracts/AuthorizationCommands.php, RefundCommands.php` — авторизация, списание, отмена и возвраты
- `Contracts/PaymentDriver.php, PaymentDrivers.php` — SPI адаптера провайдера
- [AttemptWorker](src/Contracts/AttemptWorker.php) — воркер отправки попыток
- [CallbackCustody](src/Contracts/CallbackCustody.php) — входящие callback-и провайдера
- `Contracts/ReconciliationCommands.php, RepairCommands.php` — сверка и защищённый ремонт
- [ExecutionQueries](src/Contracts/ExecutionQueries.php) — чтение

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/execution/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Concurrency Contract Drill Feature Support).

## Зависимости

- При установке требует модули: `platform` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-ledger`, `billium-platform`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/execution/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/execution/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
