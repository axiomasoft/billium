# axiomasoft/billium-ledger

Субледжер дебиторской задолженности: обязательства, счета, кредит-ноты, распределения, намерения расчёта, кредит клиента и наблюдения платежей. Все записи идут через защищённые процедуры PostgreSQL в одной корневой транзакции.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [Ledger](src/Contracts/Ledger.php) — корневые денежные команды
- [LedgerQueries](src/Contracts/LedgerQueries.php) — аутентифицированное чтение без побочных эффектов
- [LedgerParticipants](src/Contracts/LedgerParticipants.php) — участие в корневой транзакции другого модуля (коррекции, нумерация)
- [ObservationApplier](src/Contracts/ObservationApplier.php) — применение аутентифицированных наблюдений платежей

Консольные команды: `billium:ledger:drain-parked`, `billium:ledger:reconcile-refunds` (`src/Internal/Console`).

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/ledger/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Commands Concurrency Contract Database Feature Observation Queries Schema Unit).

## Зависимости

- При установке требует модули: `platform` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-platform`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/ledger/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/ledger/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
