# Архитектура и каталог общих примитивов Billium

## 1. Граница ядра и зависимости

**Критерий лёгкого ядра.** В CI собирать `cargo check -p billium-core --no-default-features`, сохранять `cargo tree -p billium-core -e normal`, отклонять HTTP, async runtime, БД, SDK провайдеров, домены и продуктовые зависимости в этом дереве. Повторить проверку для billium-ports. Чистая функция расчёта запускается с переданными временем и правилами в обычном unit-тесте. Новую абстракцию помещают в core, только если она является общим контрактом и у неё известны потребители. Например, смена провайдера оплаты затрагивает порт execution и composition root.

| Слой | Принимает решение | Пример |
|---|---|---|
| domain | Чистые значения, разрешённые переходы и инварианты. Из времени, порядка и округления делаются явные входы | ledger вычисляет остаток, rating рассчитывает версионированный тариф |
| ports | Минимальные traits и предметные DTO, принадлежащие вызывающему сценарию. Общие CommandBus/SemanticQuery вынесены в billium-ports | Refund capacity, DocumentRenderer, PricingStrategy |
| application | Оркестрация команды/запроса, выбор политики, контроль транзакционной границы, образование событий | Подтверждённое наблюдение создаёт изменение AR и запись для outbox |
| adapters | Перевод wire/БД/host SPI. SQL и миграции собраны в billium-store-pg по модульным каталогам, HTTP — в billium-api, DI — в server | Связать `ledger::ports` с существующей PG-рутиной, подключить фискальный callback |

В исходниках модуля использовать `src/{domain,ports,application,adapters}/` по назначению. Один файл имеет предметное имя и один повод меняться. Новый Rust/SQL/PHP-файл укладывается в 450 строк. Публичный фасад экспортирует типы и порты через стабильные пути. Узкий интерфейс конкретного расширения принадлежит его модулю. Только server собирает все выбранные реализации. В Cargo.toml домена зависимости направлены к core/ports; предметный обмен через application ports, корневую транзакцию или сохранённую команду исключает циклы. Настоящая зависимость установки (например, schedule требует rating) проверяется manifest независимо от компиляции.

**Проверка сборок.** В P1.4 проверить матрицу правил композиции M/O/X по installation manifest (все четыре профиля); в P2.4 собрать первый исполняемый профиль `ledger-only`; в P7.3 добавить полную CI-матрицу Cargo-сборок (минимальный core, ledger-only, standalone без HTTP и полный remote). Cargo features управляют включением адаптеров и optional dependencies, installation manifest управляет допустимыми модулями у клиента. Запущенный профиль публикует пересечение собранных, разрешённых и готовых возможностей. В CI проверять дерево зависимостей каждого минимального профиля отдельно от all-features и старт на пустой схеме. Объявление отсутствующего драйвера даёт диагностируемый отказ до egress.

## 2. Каталог переиспользования

Проверено по локальным экспортам и AST-индексу поверх `a94f00545979a00072bfae631071b572ae05e3b1`. При незакоммиченных изменениях актуальность подтверждает `billium-ctx verify-freshness`, а не один Git SHA. Донорские источники и намеренные различия диапазонов сохраняются в [source-parity](../source-parity.md).

| Назначение | Локальный публичный путь | Контракт для потребителя |
|---|---|---|
| Точный денежный wire | `billium_core::{Money,WireMoney,MoneyWire,CurrencyCode}` | Signed i64 minor, строковый JSON; `parse_legacy` требует scale, `parse_finbridge` допускает точное эквивалентное представление. AiFina самостоятельно проверяет свой меньший бухгалтерский диапазон. |
| Округление и распределение | `billium_core::{RationalRate,RoundingMode,div_rounded,apply_rational_rate,MoneyAllocation}` | Явный режим, i128 intermediate, Hamilton с сохранением суммы/знака; indexed tie-break сохраняет порядок legacy. |
| Идентификаторы и время | `billium_core::{PrefixedUlid,MonotonicUlidGenerator,DecimalId,BusinessDate,DateRange,UtcTimestamp}` | Prefixed ULID, decimal-string counters, строгий UTC Z и до 6 знаков долей секунды; время вводится явно. |
| Канонизация и ошибки | `billium_core::{scan_json_strict,StrictJson,ProblemCode,ProblemDetails}` | Strict duplicate/I-JSON validation, RFC 8785 bytes/digests, RFC 9457 error policy. Не заменять обычной сериализацией JSON. |
| Подписи | `billium_wire::{Ed25519Signer,Ed25519Verifier,sign_json,verify_json}` | Ed25519(JCS), неизменный wire-header; права и область ключа проверяет вызывающий адаптер. |
| CQRS | `billium_ports::{CommandBus,SemanticQuery,PortFuture,WireSigner,WireVerifier}` | Transport-independent ports без axum/sqlx/tokio; записи только через command bus. |
| Финансовая атомарность | `billium_platform::{FinancialCommand,AppliedCommand,OutboxEvent,CommandReceipt,FinancialOperation,JsonObject}`; `billium_store_pg::PgFinancialRunner` | Receipt, домен, outbox и активные проекции фиксируются одним commit; внешние эффекты после durable admission. |
| Scoped PostgreSQL | `billium_store_pg::{PgStore,TenantTx,TenantScope,FinancialContext,AdoptedSession}` | Paired FORCE RLS, local GUC prologue, app role, session fencing; не создавать отдельный SQL transaction wrapper. |
| Доставка и чтение истории | `billium_store_pg::{PgRelay,PgInbox,PgFeed}`; `billium_platform::{FeedCursor,FeedFilter,FeedSelection}` | Durable custody, leased delivery, подписанный cursor, scoped selection и replay; не дублировать inbox/outbox. |
| PG19 и сценарии | `billium_testkit::{TestPg19,TestPostgres,Scenario}` | Один shared OnceLock container на файл; независимые expected values, scoped fixture и явные clocks/IDs. |
| Поиск повторного использования | `billium-ctx build|locate|slice|verify-freshness` | Публичные объявления и зависимости из живых Cargo sources; sourceTreeSha256 учитывает содержимое и пути. |
Точные pins для реализации брать из L0 и сверять с `Cargo.lock` донорского workspace на старте карточки. Rust Edition 2024, resolver 3, rustc ≥ 1.99.1; PostgreSQL 19, sqlx 0.9, sea-query 1.0.2 и sea-query-sqlx 0.9.1; HTTP на Axum 0.8 и OpenAPI 3.1. Во внешнем runtime отсутствует зависимость от локального пути в соседний репозиторий. Экстракцию общего crate имеет смысл делать при наличии двух мигрирующих владельцев и согласованной версии. До этого портируются только используемые чистые примитивы и их тесты.

### Два случая, где общий примитив требует отдельного контракта

- **Масштаб суммы.** У legacy MoneyWire правила BC-MW-03/05 требуют ровно scale знаков валюты. Для RUB `146400.0` на этом входе даёт `billium.money.scale_invalid`. Вектор FinBridge 009 принимает именно такую форму повторной доставки и нормализует её для economicContentSha256. Определить две явно именованные точки чтения поверх одной целочисленной конверсии. Производитель выводит полный scale, вход legacy сохраняет прежнюю строгость, профиль приёма FinBridge проверяет точную представимость. Digest транспорта всегда считается по полученному конверту до денежной нормализации.
- **Равные остатки.** BC-MW-15 отдаёт оставшийся minor меньшему индексу. У AiFina `MoneyAllocation::allocate_indexed` реализует нужный порядок, у `allocate_keyed` другой tie-break. Для legacy сохранять позицию из запроса, проверить нулевой вес, отрицательный total и веса в допустимой исходным codec разрядности. При больших весах сначала использовать точное сокращение/проверяемое расширенное целое из библиотеки, подтвердить результат на PHP Brick и на Dart. Ввести отдельное согласование только если понадобится менять существующий диапазон. Режим округления legacy wire принимает только объявленные HALF_EVEN/HALF_UP; у usage имеется собственная версия down/up/half_up/half_even.

## 3. Как добавить расширение

| Изменение у клиента | Где расширять | Контракт при установке и обновлении |
|---|---|---|
| Новый PSP или фискальный драйвер | Rust adapter к execution::ports либо подписанный callback в отдельном пакете хоста | Передать capability, версию, merchant/credential refs, поддерживаемые действия, гарантии lookup/callback. Квалифицировать timeout после эффекта. Старые intent остаются на прежней привязке до завершения |
| Своя тарификация или агрегатор | Implement PricingStrategy или MetricReducer, зарегистрировать (id, version) при сборке приложения | Прогнать общий golden на нулевой, граничной и большой величине. Старое правило закреплено в booking/snapshot, новая версия доступна для новых оснований |
| Собственный рендер, доставка, consent | Реализовать узкий порт documents/collection и привязать через конфигурацию установки | Детерминированный render по immutable document snapshot, идемпотентность доставки, проверка guard перед списанием |
| Новый потребитель событий | Зарегистрировать отдельную подписку feed/FinBridge с собственной областью и ack | Bootstrap, собственный cursor, проверка подписи, повтор по идентичности, восстановление из offline архива |
| Новый предметный модуль | Добавить crate с manifest, требуемыми модулями, версиями схем, владельцем данных, портами и четырьмя слоями | Добавить optional feature и регистрацию в server, свой migration stream и capability, отказ запуска при отсутствующем порте, историю и draining при выключении |

Пример настройки проекта: в ledger-only добавить renderer означает включить documents, выполнить его поток миграций, привязать DocumentRenderer, проверить readiness и readRender. Для регулярного списания в той же установке сначала потребуется разрешённая композиция с execution и collection и квалифицированным PSP; одного регистрационного флага недостаточно. Переопределять можно стратегию или адаптер в явной точке расширения. Tenant isolation, идемпотентность, бухгалтерская идентичность факта и однократное владение записью являются обязательствами общей системы.

## 4. Атомарность и эволюция БД

Логический порядок финансовой команды — валидировать контекст → открыть TenantTx → зарезервировать/проверить ключ → проверить допуск под блокировкой → применить переход → записать receipt, outbox и активные финансовые проекции → commit. Экономическое основание сохраняется вместе с переходом даже до подключения экспортёра. Внешний driver/renderer/wakeup вызывается после commit из сохранённой работы с ключом. Чтение через SemanticQuery идёт в TenantTx без финансовых побочных эффектов. Вызовы хоста, завязанные на незавершённую SQL-транзакцию, заменяются корневой командой с полным набором атомарных участников.

Мигратор использует expand → backfill с checkpoints → проверка constraints → переключение читателей → contract после окна совместимости. При невозможности восстановить исходный receipt или FK по старому числовому ключу область остаётся в recovery. Новую таблицу FinBridge вводим для неизменяемой проекции и позиции на watermark. Объединение исходных таблиц требует доказать сохранность их уникальности, scope, retention, изоляции и истории. Экономия SQL-строк сама по себе причиной для объединения не служит.
