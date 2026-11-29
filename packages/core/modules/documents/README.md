# axiomasoft/billium-documents

Юридические документы: версионированные профили, финализация налогового снимка через CAS, серии нумерации продавца и атомарный выпуск документа вместе со счётом ledger.

## Точки входа

Пути относительно `src/`. Публичные типы помечены `#[Api]`, точки расширения хоста — `#[Spi]`.

- [LegalDocumentIssuer](src/Contracts/LegalDocumentIssuer.php) — выпуск документа
- [DocumentFinalizationService](src/Contracts/DocumentFinalizationService.php) — черновик и налоговый снимок
- [DocumentRenderService](src/Contracts/DocumentRenderService.php) — асинхронный рендер
- `Contracts/DocumentRenderer.php, DocumentStorage.php, DocumentDelivery.php, DocumentTaxSnapshotPort.php` — порты хоста
- [LegalDocumentQueries](src/Contracts/LegalDocumentQueries.php) — чтение

## Устройство

- `src/Contracts`, `src/Data` — публичная поверхность; другие модули импортируют только их.
- `src/Internal` — реализация; из других модулей не импортируется (проверяет `packages/core/tests/Arch/ModuleBoundariesTest.php`).
- `src/Laravel` — сервис-провайдер и объявление возможностей; ядро подключает модуль через `Billium\Core\Plugins`.
- Миграции: `packages/core/database/migrations/documents/` (сырой SQL в PHP-миграциях, только вперёд).
- Тесты: `tests/` (Feature Unit).

## Зависимости

- При установке требует модули: `platform`, `ledger` (`specs/modules.json`).
- Пакеты кода: `billium-contracts`, `billium-core`, `billium-ledger`.

## Проверки

```bash
vendor/bin/pest packages/core/modules/documents/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/documents/tests --group=pg
```

[Интерфейсы модуля](src/Contracts) · [Зафиксированные сигнатуры API и SPI](resources/contracts/php-api.json)
