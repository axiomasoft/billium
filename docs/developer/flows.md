# Взаимодействие модулей

При разборе операции сначала найдите границу фиксации. Например, execution может принять команду до ответа провайдера, а inbox — сохранить наблюдение до расчёта остатка. Ниже показано, какой компонент подтверждает каждый шаг. [Одна команда в исходниках](architecture.md#путь-одной-команды) · [Правила корневой транзакции](locking.md)

## Обязательство, счёт и оплата (без execution)

В композиции `ledger-only` хост записывает обязательства, внешний исполнитель принимает оплату, а Billium получает наблюдение и распределяет деньги. Этот путь доступен и во встроенной композиции по умолчанию.

```mermaid
sequenceDiagram
    participant Host as Хост
    participant L as Ledger
    participant Ext as Внешний исполнитель
    participant O as Outbox
    Host->>L: RecordObligation (commandKey)
    L->>O: obligation.created.v1
    Host->>L: CreateInvoice / IssueInvoice
    L->>O: invoice.issued.v1
    Host->>L: DeclareSettlementIntent (цели оплаты)
    Ext->>L: payment.observation.v1 (cumulative totals)
    L->>L: запись наблюдения → проекция платежа → распределение pro_rata_open/1
    L->>O: payment.outcome.v1, allocation.applied.v1
    Host->>L: LedgerQueries::paymentStatus / dueObligations
```

Если подтверждение списания пришло до `DeclareSettlementIntent`, ledger уже может показать деньги в `paymentStatus.observed`. Он сохраняет ревизию наблюдения, учитывает последовательность партиции и откладывает распределение. Без привязки к расчётному аккаунту он не создаёт доступный платёж. Поэтому следующий независимый платёж может обработаться, а долг по первому останется открытым. Когда появится намерение расчёта, `billium:ledger:drain-parked` повторит применение. Повторная доставка уже применённой ревизии вернёт прежнюю квитанцию. [Тест опоздавшего намерения](../../packages/core/modules/ledger/tests/Feature/MissingIntentPaymentVisibilityTest.php)

## Исполнение платежа (execution)

Для одного успешного списания нужны три отдельные фиксации: принятие команды, применение подтверждённого факта провайдера и применение наблюдения в ledger. Между ними хост может увидеть зарегистрированную операцию с ещё открытым долгом.

```mermaid
sequenceDiagram
    participant H as Хост
    participant X as Execution
    participant W as AttemptWorker
    participant P as Провайдер
    participant R as EvidenceReducer
    participant O as Outbox платформы
    participant L as Ledger
    H->>X: payment.execute.v1
    X-->>H: admission после фиксации операции и попытки
    W->>X: claim и переход в dispatching
    W->>P: отправка после фиксации
    alt Пришло свидетельство
        P-->>W: результат провайдера
        W->>X: сохранить свидетельство для обработки
    else Исход неизвестен
        W->>X: сохранить unknown
        W->>P: поиск у исходного провайдера
        P-->>W: свидетельство при успешной сверке
        W->>X: сохранить результат поиска
    end
    X->>R: работа по проверенному свидетельству
    R->>O: в одном корне с денежной ревизией записать команду наблюдения
    O->>L: отдельная аутентифицированная доставка
    L->>L: применить проекцию и распределить по целям
```

`AttemptWorker::dispatch` закрепляет идентичность попытки и сохраняет результат транспорта. При потере ответа обычный путь восстановления использует `recover`. Отдельный метод `replayOriginalWithinWindow` требует разрешения на точное воспроизведение исходного запроса в допустимом окне. [API воркера](../../packages/core/modules/execution/src/Contracts/AttemptWorker.php) · [Реализация отправки и поиска](../../packages/core/modules/execution/src/Internal/Dispatch/OneAttemptWorker.php)

`EvidenceReducer::reduce` применяет проверенное свидетельство. Для подтверждённого списания он завершает попытку и записывает внутреннюю команду с `payment.observation.v1` через `PaymentObservationSink`. В этот момент таблица распределений ещё пуста. Запись появляется после доставки в ledger, когда есть применимая цель погашения. [Публикация внутренней команды](../../packages/core/modules/execution/src/Internal/Publication/PlatformPaymentObservationSink.php) · [Сквозной тест обеих границ](../../packages/core/modules/execution/tests/Concurrency/EvidenceReducerTest.php)

## Usage → rating → ledger

```mermaid
flowchart LR
    F[usage.fact.v2] --> A[агрегат окна<br/>watermark + полнота источников]
    A -->|финальный| R[rating: PriceVersion + tiers + налог]
    Q[QuantitySnapshot] --> R
    P[Фиксированная цена за период] --> R
    S[schedule: CommercialPeriod / появление] --> R
    R --> B[RatedBasis с digest]
    B -->|однократная проводка| L[ledger: obligation]
    R -->|поздний факт| C[коррекция: связанное обязательство или кредит-нот]
```

- Ключ записи факта включает продавца, окружение, источник, `factId` и ревизию. При повторе принятого факта с тем же digest `submitUsageFact` (v2) возвращает сохранённую квитанцию, а при другом digest сообщает `billium.idempotency.conflict`. У `acceptUsageFact` (v1) этим случаям соответствуют результаты `duplicate` и `conflict`. [Проверки приёма факта](../../packages/core/modules/usage/tests/Feature/UsageAdmissionTest.php)
- Для тарификации по потреблению нужен финальный агрегат. Другими входами служат согласованное хостом количество или фиксированные условия периода. Если `RatingPreparer::prepare` возвращает `RatingHold`, проводку отложите до устранения указанной причины. [Контракт подготовки](../../packages/core/modules/rating/src/Contracts/RatingPreparer.php)
- `billium_rating_booking` вставляется один раз на базу, поэтому повтор не создаёт второго обязательства.

Отрицательная коррекция сначала использует доступную для кредитования сумму исходного обязательства, затем при
необходимости — связанных дочерних обязательств в порядке ревизий коррекции. Для каждой используемой части нужен
выставленный счёт: иначе подготовка возвращает `RatingHold` с `billium.rating.invoice_not_issued`. Недостаточная общая
сумма для кредитования также оставляет коррекцию на удержании. Применение записывает связанные кредит-ноты в одном
корне и не меняет содержимое выставленных счетов. [Проверка нескольких обязательств](../../packages/core/modules/rating/tests/Feature/CorrectionIntegrationSmokeTest.php)

## Коммерческий период и начисление по графику

```mermaid
sequenceDiagram
    participant Host as Хост
    participant S as Schedule
    participant R as Rating
    participant L as Ledger
    Host->>S: график (PeriodPolicy: зона, якорь, частота, DST)
    S->>S: IntervalResolver: интервал по ordinal от исходного якоря
    Host->>S: OccurrenceService.ensureOccurrence
    Host->>R: RatingPreparer.prepare (период, цена, входы)
    Host->>R: при успешной подготовке RatingBooking.book
    R->>L: при создании долга — LedgerParticipants.recordObligation
    Host->>S: пересмотр графика
    S->>S: заменить запланированные начисления
    S->>S: скорректировать проведённые отдельной связанной записью
```

Денежная идентичность появления — `(seller, component, purpose, interval)`. Ordinal всегда считается от исходного
якоря: 31 января → 28/29 февраля → 31 марта.

`AgreementRevisionCommit::commit` сверяет digest, ожидаемую ревизию и поколение отмены с сохранённой котировкой.
Повтор уже зафиксированной котировки с совпадающими исходными параметрами возвращает сохранённую квитанцию даже после
истечения срока, изменения или отмены соглашения; границы периода заново не вычисляются. Для новой фиксации проверка условий хоста выполняется до
блокировки компонента, а наличие уже зафиксированной котировки повторно проверяется под блокировкой. [Проверка сохранённого периода и повтора](../../packages/core/modules/schedule/tests/Feature/CommercialPeriodPersistenceTest.php)

`ScheduleQueries::dueSchedules` возвращает графики страницами от 1 до 500 записей в порядке `(next_occurrence_at, id)`.
Сохраняйте один `asOf` для всего обхода: курсор привязан к нему, продавцу и окружению. График с действующей на момент
`asOf` арендой или временем повтора после `asOf` в выборку не входит. [Контракт запросов](../../packages/core/modules/schedule/src/Contracts/ScheduleQueries.php) · [Реализация выборки](../../packages/core/modules/schedule/src/Internal/Services/DatabaseScheduleQueries.php)

## Юридический документ

```mermaid
sequenceDiagram
    participant Host as Хост
    participant D as Documents
    participant Tax as DocumentTaxSnapshotPort (хост)
    participant L as Ledger
    participant Rn as DocumentRenderer (хост)
    participant St as DocumentStorage (хост)
    Host->>D: DocumentFinalizationService.createDraft
    Host->>D: finalizeWithTaxPort
    D->>D: Tx 1: draft → finalizing
    D->>Tax: resolve (вне транзакции)
    D->>D: Tx 2: CAS → snapshot_ready
    Host->>D: issueInvoiceDocument
    D->>L: один корень: issueInvoice (ранги 70, 80)
    D->>D: сверка сумм и строк, номер из серии (ранг 130)
    Host->>D: requestRender, затем executeRender
    D->>Rn: рендер вне транзакции
    D->>St: сохранение вне транзакции
    D->>D: прикрепить результат к ревизии
```

Черновик остаётся в состоянии `draft` до явного запуска финализации. Вызов `finalizeWithTaxPort` требует отсутствия открытой транзакции. Метод фиксирует переход в `finalizing`, получает налоговый снимок у хоста и сверяет ревизию перед его присоединением. При исключении порта сохраняется событие `tax_port_failed`. Юридическая выдача и запрос рендера имеют отдельные точки входа. [Финализация](../../packages/core/modules/documents/src/Contracts/DocumentFinalizationService.php) · [Юридическая выдача](../../packages/core/modules/documents/src/Contracts/LegalDocumentIssuer.php) · [Рендер и чтение](../../packages/core/modules/documents/src/Contracts/DocumentRenderService.php)

Хост реализует идемпотентный `DocumentStorage`: повтор сохранения с тем же детерминированным `uploadKey` должен
использовать тот же `blobRef`. При очистке осиротевшего объекта Billium сначала фиксирует состояние `deleting`,
затем вызывает `deleteOrphan()` вне транзакции. Этот метод должен вернуть `true` и при успешном удалении, и если объект
уже отсутствует в запрошенной области продавца и окружения; при временной ошибке или несовпадении области — `false`
или исключение. Неуспешное удаление оставляет объект в `deleting` для повторной попытки. [Контракт хранилища](../../packages/core/modules/documents/src/Contracts/DocumentStorage.php)

## Фискальный чек

Получение фискального чека имеет свой идентификатор и собственный исход. В профиле, где Billium исполняет платёж, `FiscalOrchestrator` готовит намерение из фактического эффекта и политики. Перед обращением к драйверу он сохраняет состояние `submitted`. Благодаря этому после сбоя воркер может искать уже зарегистрированный чек по прежней идентичности. Состояние чека можно читать независимо от денежного результата.

| Состояние намерения | Действие |
| --- | --- |
| `prepared` | `dispatchIntent` фиксирует отправку, затем вызывает `FiscalDriver::registerReceipt` вне транзакции. |
| `submitted`, `unknown` | `lookupIntent` использует `findReceipt`. Оркестратор также принимает проверенный callback и сохраняет свидетельство ответа. |
| `intervention` | Требуется разбор. Обычная очередь поиска выбирает намерения в разрешённых для lookup состояниях. |
| `registered`, `rejected_terminal` | Исход регистрации окончателен. |

При неизвестном результате повторно регистрировать чек нельзя: используйте поиск исходной регистрации или проверенный
callback. Если фискальная политика требует чек и доступен маршрут отправки, намерения строятся по подтверждённым фактическим эффектам провайдера,
в том числе по каждому подтверждённому возврату сверх локальной ёмкости; неподтверждённый возврат не создаёт намерение.
При автоматической синхронизации платежа внешней системы Billium использует свидетельство внешнего исхода
`FiscalExternalOutcome`: сам факт оплаты не подтверждает регистрацию чека.

[API оркестратора](../../packages/core/modules/execution/src/Contracts/Fiscal/FiscalOrchestrator.php) · [Контракт драйвера](../../packages/core/modules/execution/src/Contracts/Fiscal/FiscalDriver.php) · [Критерии поиска и завершения](../../packages/core/modules/execution/src/Enums/Fiscal/FiscalIntentState.php)

## Outbox и доставка событий

```mermaid
sequenceDiagram
    participant M as Модуль
    participant DB as PostgreSQL
    participant Relay as billium:outbox:relay
    participant Pub as EventPublisher (хост)
    participant Cons as Потребитель feed
    M->>DB: событие outbox в той же корневой транзакции
    Relay->>DB: claim доставки (по получателю)
    Relay->>Pub: publish вне транзакции
    alt успех
        Relay->>DB: ACK (CAS по токену claim)
    else ошибка
        Relay->>DB: backoff, после бюджета — park
    end
    Cons->>DB: feed/open → feed/bootstrap (snapshot + lease)
    Cons->>DB: feed/bootstrap/ack после атомарной фиксации курсора
    Cons->>DB: feed/read (хвост по курсору tx_id, id)
```

- Событие и денежное изменение фиксируются вместе; публикация — после COMMIT.
- Внутренние команды (`--commands`) идут отдельной полосой и не попадают в публичный feed.
- Очистка (`billium:outbox:prune`) не переходит нижнюю границу retention и живые пины; устаревший курсор получает
  `423 billium.recovery.required` и требует нового bootstrap. Подробно — [outbox-feed.md](../operations/outbox-feed.md).

## Входящие наблюдения (inbox)

```mermaid
flowchart LR
    In[доставка от источника] --> Auth{полномочие источника<br/>из principal}
    Auth -- нет --> Deny[403, без строк]
    Auth -- да --> Inbox[billium_inbox_message<br/>дедупликация по digest]
    Inbox --> Seq{последовательность<br/>партиции}
    Seq -- разрыв --> Park[parked_gap]
    Seq -- смена происхождения --> Rec[recovery_required → bootstrap партиции]
    Seq -- по порядку --> Apply[ledger.observation_apply<br/>одно событие на корень]
```

Ответ `202` с типом `ledger.observation_custody.v1` подтверждает сохранение входящего сообщения. Чтобы определить, изменился ли остаток, проверьте применённую ревизию в ledger. [Контракт чтения](../contracts/ledger-queries.md)

## Collection: взыскание

```mermaid
sequenceDiagram
    participant W as DueCollectionWorker
    participant L as Ledger
    participant C as Collection
    participant G as CollectionConsentGuard (хост)
    participant R as CollectionRecoveryWorker
    participant X as Execution
    W->>L: dueObligations(asOf, cursor)
    W->>C: дела с наступившим next_attempt_at
    C->>G: проверка согласия
    C->>C: Tx: шаг + цель погашения + команда исполнения + работа
    R->>G: повторная проверка перед отправкой
    R->>X: сохранённая идентичность платежа и тело
    X-->>L: наблюдение → распределение
    R->>C: продвижение шага после применения исхода в ledger
```

Публичный вход для запуска исполнимого шага — `DunningCaseService::authorizeCollection`. Вызов `planStep` записывает шаг, которым управляет хост. Для него требуется право `billium.collection.direct_step_lifecycle`. [Контракт управления делом](../../packages/core/modules/collection/src/Contracts/DunningCaseService.php)

Воркеры на схеме — внутренние классы модуля. `DueCollectionWorker::schedule` читает страницу обязательств расчётного аккаунта из согласия, отбирает открытые дела того же поколения с наступившим сроком и передаёт следующий курсор. Повтор использует закреплённую идентичность шага. [Выбор дел](../../packages/core/modules/collection/src/Internal/Work/DueCollectionWorker.php) · [Восстановление шага](../../packages/core/modules/collection/src/Internal/Work/CollectionRecoveryWorker.php)

Отказ без эффекта закрывает намерение погашения через ledger. Требование действия клиента не считается ни оплатой, ни
отказом. Подробно — [collection.md](../operations/collection.md).

## Внешний импорт

Импорт истории — `preview` → `apply` → `resume` → `reconcile` с двумя корнями для наблюдений платежей; см.
[эксплуатацию импорта](../import/import-operations.md) и [передачу полномочий](../import/authority-handoff.md).

## Жизненный цикл модуля

```mermaid
stateDiagram-v2
    [*] --> accepting
    accepting --> draining: новые намерения запрещены
    draining --> accepting: resume
    draining --> recovery_only: дренирование завершено
    recovery_only --> retired: свидетельства владельца проверены
    retired --> [*]
```

Чтение истории и повтор квитанций доступны во всех состояниях; данные никогда не удаляются автоматически. Переход —
`Installation::transitionModule(ModuleTransitionRequest)`; см. [module-lifecycle.md](../operations/module-lifecycle.md).
