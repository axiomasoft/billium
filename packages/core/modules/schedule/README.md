# axiomasoft/billium-schedule

Коммерческие периоды, появления к оплате и ревизии графиков с точными до микросекунды идентичностями.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [CommercialPeriods](src/Contracts/CommercialPeriods.php) — разрешение периодов
- [IntervalResolver](src/Contracts/IntervalResolver.php) — календарные интервалы от исходного якоря
- [OccurrenceService](src/Contracts/OccurrenceService.php) — создание и идентичность появлений
- [AgreementRevisionCommit](src/Contracts/AgreementRevisionCommit.php) — фиксация ревизий соглашения
- [ScheduleQueries](src/Contracts/ScheduleQueries.php) — чтение

## Устройство

- Публичные типы и точки расширения отмечены `#[Api]` и `#[Spi]`; они могут находиться в `src/Contracts`, `src/Data`, `src/Enums`, `src/Events`, `src/Exceptions` и `src/Laravel`.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/schedule/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Feature Support Unit).

## Зависимости

- При установке требует модули: `platform`, `rating` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-platform`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/schedule/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/schedule/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
