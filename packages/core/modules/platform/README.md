# axiomasoft/billium-platform

Инфраструктура, на которой строятся все денежные модули: состояние установки и финансовой сессии, квитанции идемпотентности, транзакционный outbox и его relay, аутентифицированный inbox, партиции feed и реестр контрактов событий.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- `Contracts/Installation` — установка, состояние модулей, финансовые сессии
- `Contracts/Idempotency` — захват ключа идемпотентности первой записью
- `Contracts/Outbox` — outbox внутри корневой транзакции владельца
- `Contracts/Inbox` — охрана аутентифицированных входящих доставок
- `Contracts/Feed` — партиции и подписки feed
- `Contracts/EventContracts` — зарегистрированные контракты событий
- `Contracts/Import, Contracts/Migration` — внешний импорт и передача полномочий
- `Contracts/Accounting` — выгрузка учётных фактов

Консольные команды: `billium:installation:init`, `billium:outbox:relay`, `billium:outbox:prune`, `billium:event-contracts:register` (`src/Internal/Console`, `src/Internal/Installation`).

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/platform/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Concurrency Drill Feature Import Inbox Migration Outbox Support Unit).

## Зависимости

- При установке требует модули: — (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/platform/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/platform/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
