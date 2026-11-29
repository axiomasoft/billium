# Модули

Нормативный реестр модулей — `specs/modules.json` (форма — `specs/schema/module-descriptor.json`); копию в пакете
`packages/core/resources/modules.json` генерирует `scripts/spec/export-modules.py`, а
`scripts/spec/check-module-compatibility.py` сверяет её с кодом, миграциями, конфигурацией и этим документом.
Модули живут внутри `billium-core`; произвольной регистрации внешних плагинов нет: Billium не регистрирует модули хоста,
не создаёт их таблицы и не запускает их миграции.

## Сводка

| Модуль | Назначение | Требует модули | Обязательные порты | Таблиц | Схема |
|:--|:--|:--|:--|--:|--:|
| `platform` | установка и финансовая сессия, идемпотентность, outbox и relay, inbox, feed, реестр контрактов событий, импорт, маршрутизация полномочий, учётные факты | — | `FinancialAuthorityEvidence` | 31 | 4 |
| `ledger` | обязательства, счета, кредит-ноты, распределения, customer credit, наблюдения платежей, расхождения, чтения | platform | `AuthContext`, `SellerContext`, `AuthorizationVerdict`, `FinancialSessionAdmission` | 21 | 5 |
| `usage` | метрики, приём фактов, агрегаты и финальность | platform | — | 13 | 2 |
| `rating` | версии цен, тарификация, налоговые снимки, проводка в ledger, коррекции | platform | — | 13 | 2 |
| `schedule` | коммерческие периоды, графики, появления к оплате, коррекции | platform, rating | — | 11 | 3 |
| `documents` | юридические документы, нумерация, рендеринг, коррекции | platform, ledger | `DocumentRenderer` | 10 | 4 |
| `execution` | исполнение платежей, попытки, lookup, callback, возвраты, сверка с провайдером, фискализация | platform | `PaymentDrivers`, `WriterAdmission`, `DispatchEgress`, `MerchantCredentials`, `ProviderAbsenceVerifier`, `ExecutionOriginResolver`, `AdapterQualification`, `ExecutionReadiness` | 35 | 4 |
| `collection` | согласия, dunning, авторизация взыскания, очередь работ, уведомления | platform, ledger, execution | `CollectionConsentGuard` | 17 | 5 |

Необязательные порты: platform — `EventPublisher`; documents — `DocumentStorage`, `DocumentDelivery`,
`TaxSnapshotPort`; execution — `CallbackPayloadArchive`, `OriginalReplayAuthority`, `OriginalIdentityArchive`;
collection — `CollectionNotificationPort`.

## Граф зависимостей запуска

Стрелка `a --> b` означает «модуль b требует модуль a».

```mermaid
flowchart LR
    platform --> ledger
    platform --> usage
    platform --> rating
    platform --> schedule
    rating --> schedule
    platform --> documents
    ledger --> documents
    platform --> execution
    platform --> collection
    ledger --> collection
    execution --> collection
```

Внутренний DAG: ledger→platform; usage→platform; rating→platform; schedule→platform+rating;
documents→platform+ledger; execution→platform (порты исполнения перечислены в таблице выше); collection→platform+ledger+execution. Нельзя включить schedule без rating или collection
без execution; «просто выключить отправку» недостаточно.

Зависимости кода (`composer.json`) шире: rating содержит адаптеры к usage, schedule и ledger и использует их, когда те
включены; см. [architecture.md](architecture.md#направление-зависимостей-кода).

## Композиции

| Композиция | platform, ledger | usage, rating, schedule, documents | execution | collection | server | `WriterAdmission` |
|---|---|---|---|---|---|---|
| Встроенная композиция по умолчанию | M | O | X | X | O | X |
| `standalone-billium` | M | O | O | O | X | — |
| `remote-billium` | M | O | M | O | M | — |
| `ledger-only` | M | O | X | X | M | X |

`M` — обязателен, `O` — по выбору, `X` — запрещён. В режиме `ledger-only` и во встроенной композиции по умолчанию оплату исполняет внешняя система. Для этих композиций запрещены execution, collection и порт `WriterAdmission`. Во встроенном режиме HTTP-сервер можно подключить отдельно. Композиция `remote-billium` требует execution. Значение конфигурации по умолчанию закреплено в [конфигурации ядра](../../packages/core/config/billium.php). Попытка включить запрещённый
модуль отклоняется при старте (`module.composition_forbidden`). Выбор и настройка — [конфигурация](../guide/configuration.md).

Отдельное понятие — профили smoke-проверки `contract-only`, `embedded`, `standalone`, `remote` в
`scripts/smoke/profile-matrix.sh`: они проверяют поставку пакетов (только контракты; ядро без сервера; ядро в процессе;
ядро с сервером), а не композиции модулей.

## Порты

Реестр `ports[]` задаёт, кто предоставляет порт (`host` или модуль):

| Порт | Кто связывает | Зачем |
|:--|:--|:--|
| `AuthContext`, `SellerContext`, `AuthorizationVerdict` | хост | аутентифицированный вызывающий, продавец, решение авторизации |
| `FinancialSessionAdmission`, `FinancialAuthorityEvidence` | хост | допуск денежных записей и свидетельства полномочий сессии |
| `WriterAdmission`, `DispatchEgress` | хост | допуск исходящих эффектов и выход в сеть для отправки |
| `PaymentDrivers`, `MerchantCredentials`, `AdapterQualification` | хост | драйверы провайдеров, учётные данные мерчанта, квалификация адаптеров |
| `ProviderAbsenceVerifier`, `ExecutionOriginResolver`, `ExecutionReadiness` | хост | доказательство отсутствия эффекта, исходный исполнитель, готовность |
| `PaymentObservationSink` | execution | записывает команду наблюдения в outbox platform в корневой транзакции редьюсера. Ledger получает её при доставке. [Адаптер outbox](../../packages/core/modules/execution/src/Internal/Publication/PlatformPaymentObservationSink.php) |
| `CollectionConsentGuard`, `CollectionNotificationPort` | хост | проверка согласия, уведомления клиента |
| `DocumentRenderer`, `DocumentStorage`, `DocumentDelivery`, `TaxSnapshotPort` | хост | рендеринг, хранение, доставка документов, налоговые снимки |
| `EventPublisher` | хост | публикация событий outbox |
| `CallbackPayloadArchive`, `OriginalReplayAuthority`, `OriginalIdentityArchive` | хост | архив callback и исходных идентичностей |

Имена в дескрипторе и типы PHP могут различаться. В проверке совместимости ядра регистрация контекста `CallerContext` отвечает сразу за `AuthContext`, `SellerContext` и `AuthorizationVerdict`. Для имени `TaxSnapshotPort` в дескрипторе documents эта проверка ищет `Billium\Documents\Contracts\DocumentTaxSnapshotPort`. Тарификация использует отдельный интерфейс своего модуля. При подключении HTTP дополнительно понадобятся порты аутентификации и авторизации самого сервера. [Проверка связей в контейнере](../../packages/core/src/Laravel/Registrars/BilliumCoreRegistrar.php) · [Подключение HTTP](../guide/server.md)

Порты и зависимости проверяются только у включённых модулей: выключенный необязательный модуль внешних зависимостей не
требует.

## Дескриптор модуля

| Поле | Смысл |
|---|---|
| `moduleId`, `schemaNamespace` | стабильный идентификатор и пространство схемы (`billium.<moduleId>`) |
| `moduleApiVersion`, `coreApiRange` | версия API модуля и диапазон core API (`min` включительно, `maxExclusive` исключительно) |
| `migrationStream`, `currentSchemaVersion`, `supportedSchemaReadRange`, `supportedSchemaWriteRange` | поток миграций (= каталог `packages/core/database/migrations/<stream>/`), последняя версия, диапазоны чтения и записи (запись ⊆ чтение) |
| `migrationIdentities` | `{id, version, checksum}`; имя и checksum опубликованной миграции не меняются |
| `requiresModules` | модуль и диапазон его API |
| `requiresPorts`, `optionalPorts` | порты хоста или других модулей |
| `emits`, `consumes` | версии wire-схем |
| `ownedTables`, `configKeys` | таблицы с префиксом `billium_` и ключи `config/billium.php`; один владелец на сущность (INV-01) |
| `disablePolicy`, `retirementPolicy`, `uninstallPolicy`, `retentionClass` | что сохраняется при отключении, блокеры вывода, правила удаления, класс хранения (`financial-permanent` или `operational-floor`) |
| `publicEvents[]`, `internalCommands[]` | публичные события и внутренние команды раздельно |

## Проверка при старте

Конфигурация проходит два разных пути. [BilliumOptions::moduleEnabled](../../packages/core/src/Configuration/BilliumOptions.php) учитывает список модулей и отдельные флаги usage, rating, schedule, documents и collection. [BilliumPluginActivationGate](../../packages/core/src/Internal/Modules/BilliumPluginActivationGate.php) передаёт решение реестру плагинов. Отчёт совместимости дополнительно учитывает состояние установленной БД и портов хоста.

`ModuleCatalog::check` сравнивает желаемую конфигурацию (`billium.modules.composition`, `billium.modules.enabled`),
дескрипторы, установленные версии схемы и связанные порты. Результат — `CompatibilityReport` с `findings[]`
(идентичности `module.*`) и порядком загрузки. Любая находка закрывает readiness для записей; liveness при этом может
быть зелёным. Проверяется:

- дубликат или неизвестный `moduleId`, цикл, отсутствующий модуль, диапазон API зависимости;
- неизвестный или несвязанный порт, запрещённый в композиции порт;
- core API вне `coreApiRange`;
- установленная схема вне диапазона чтения (`schema_read_unsupported`) или записи (`schema_write_unsupported`),
  неприменённая миграция (`migration_unapplied`);
- модуль с историей без исторического читателя (`historical_reader_missing`);
- конфликт владения таблицей, ключом или потоком, конфликт контракта события.

Ничего из этого не выполняет миграции при загрузке. Readiness сервера и `billium:server:metrics` используют тот же отчёт.

## Окно N / N−1

SemVer пакета, API модуля, wire-схема, ревизия спецификации, поток SQL, контракт драйвера и `bindingRevision` — разные
оси. При rolling-развёртывании N и N−1 читают расширенную схему; писать расширенную форму может только код, чей
диапазон записи её включает. Пример: чтение `{1,2}`, запись `{2,2}` — установленная версия 1 читается, но даёт
`schema_write_unsupported`. Новый персистентный статус не пишется раньше расширения читателя и SQL `CHECK`.

## События и команды

`publicEvents[]` — `{eventType, envelopeSchema, eventContractRevision, payloadSchemaRef, payloadSchemaDigest,
bootstrapMode, snapshotSourceKey?, retentionPolicyRef}`.

- Ledger публикует семь событий `billium.event.v1` (`obligation.created.v1`, `obligation.adjusted.v1`,
  `invoice.issued.v1`, `credit_note.issued.v1`, `allocation.applied.v1`, `payment.outcome.v1`,
  `discrepancy.recorded.v1`) с `bootstrapMode=snapshot` и ключами `ledger.obligations`, `ledger.invoices`,
  `ledger.allocations`, `ledger.payments`, `ledger.discrepancies` (реализация — `LedgerSnapshotSource`).
- Execution публикует `payment.effect.outcome.v1`, `execution.repair_recorded.v1`, `payment.certified_no_effect.v1` в
  режиме `replay_only`.
- `billium.event.v1` строгий: новый публичный тип требует новой согласованной ревизии каталога и конверта.
- Digest схемы полезной нагрузки — `sha256` канонического JSON узла схемы; `check-module-compatibility.py` его
  пересчитывает.
- `internalCommands[]` (`payment.observation.v1` у execution, `rating.correction.applied.v1` у rating,
  `collection.execute.v1` у collection) — отдельная полоса команд: они не попадают в публичный feed, каталог и
  snapshot-источники.
- Регистрация каталога — только через `EventContractRegistrar` в явной команде установки или обновления
  (`billium:event-contracts:register`). Свежий выключенный модуль строк реестра не создаёт; использованный выключенный
  сохраняет исторические.

## Отключение и вывод модуля

Жизненный цикл: `accepting → draining → recovery_only → retired`. В `draining`, `recovery_only` и `retired` новые
намерения запрещены, а чтение истории и повтор квитанций разрешены. Отключение никогда не чистит схему и данные.
Правила и процедура — [module-lifecycle.md](../operations/module-lifecycle.md).

## Изоляция контрактных пакетов

- PHP (`packages/contracts`) зависит только от PHP 8.4, `ext-mbstring`, Packman и `brick/money`/`brick/math`;
  не импортирует `Billium\Core`, `Billium\Server`, `Illuminate\*`, `PDO` и SDK провайдеров.
- Dart (`packages/contracts-dart`) зависит только от `crypto`; не импортирует `dart:io`, `dart:ffi`, HTTP- и
  DB-клиенты и никогда не пишет денежное состояние.

## Проверки

```bash
python3 scripts/spec/check-module-compatibility.py
vendor/bin/pest --filter=ProfileMatrix
bash scripts/smoke/profile-matrix.sh
```
