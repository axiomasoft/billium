# axiomasoft/billium-usage

Приём фактов потребления, атрибуция, учёт полноты источников и детерминированная агрегация по окнам. Необязателен: фиксированные цены работают без него.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [Usage](src/Contracts/Usage.php) — приём фактов
- [UsageAttribution](src/Contracts/UsageAttribution.php) — атрибуция фактов (SPI хоста)
- [SourceCompletenessIntake](src/Contracts/SourceCompletenessIntake.php) — границы полноты источников
- `Contracts/AggregationService.php, AggregationQueries.php` — заморозка и чтение агрегатов
- [MetricReducerRegistry](src/Contracts/MetricReducerRegistry.php) — версионированные редьюсеры метрик

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/usage/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Concurrency Feature Support Unit).

## Зависимости

- При установке требует модули: `platform` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-platform`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/usage/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/usage/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
