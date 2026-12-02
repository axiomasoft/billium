# axiomasoft/billium-rating

Детерминированная тарификация: неизменяемые версии цен, стратегии, пропорциональный расчёт, конвейер тарификации, налоговые снимки и коррекции с проводкой в ledger.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [RatingQuoter](src/Contracts/RatingQuoter.php) — чистая котировка без ledger
- [RatingPreparer](src/Contracts/RatingPreparer.php) — подготовка базы из входов usage и schedule
- [RatingBooking](src/Contracts/RatingBooking.php) — однократная проводка базы в ledger
- [RatingCorrection](src/Contracts/RatingCorrection.php) — коррекции выставленного
- [PricingStrategyRegistry](src/Contracts/PricingStrategyRegistry.php) — версионированные стратегии цен
- [TaxSnapshotPort](src/Contracts/TaxSnapshotPort.php) — налоговые свидетельства хоста

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/rating/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Feature Fixtures Support Unit).

## Зависимости

- При установке требует модули: `platform` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-ledger`, `billium-platform`, `billium-schedule`, `billium-usage`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/rating/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/rating/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
