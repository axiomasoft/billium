# axiomasoft/billium-collection

Взыскание просроченных обязательств: версионированные согласия (`ConsentBinding`), проверка сохранённых способов оплаты, дела dunning с охраной согласия и отмены, происхождение маршрута возврата и квитанции «требуется действие клиента».

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- `Contracts/DunningPolicyService.php, DunningCaseService.php` — политики и дела взыскания
- `Contracts/ConsentBindingService.php, ConsentQueries.php` — согласия клиента
- `Contracts/CollectionConsentGuard.php, CollectionNotificationPort.php` — порты хоста
- `Contracts/DunningQueries.php, CollectionInterventionQueries.php` — чтение
- [CollectionManualInterventionService](src/Contracts/CollectionManualInterventionService.php) — ручное вмешательство

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/collection/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Feature Unit).

## Зависимости

- При установке требует модули: `platform`, `ledger`, `execution` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-execution`, `billium-ledger`, `billium-platform`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/collection/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/collection/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
