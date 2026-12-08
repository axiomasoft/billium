# Транзакции и блокировки

Все денежные изменения Billium проходят через одну корневую транзакцию PostgreSQL, которой владеет
`OperationRunner` (`packages/core/src/Internal/Runner`). Доменные строки принадлежат своим модулям (INV-01), а порядок
блокировок един для прикладного кода и SQL-процедур.

## Корневая транзакция

```mermaid
sequenceDiagram
    participant H as Хост
    participant R as OperationRunner
    participant DB as PostgreSQL
    participant M as Модуль-участник
    H->>R: run(OperationSpec, closure)
    R->>DB: BEGIN
    R->>DB: claim идемпотентности (первая запись, UNIQUE)
    R->>DB: допуск финансовой сессии и модулей для новой записи
    R->>M: TransactionContext (тот же PDO и транзакция)
    M->>DB: объявленный план блокировок → блокировки по рангам → перечитывание
    M->>DB: запись своих строк / вызов защищённой процедуры
    M->>DB: событие outbox, если предусмотрено командой
    M-->>R: Receipt
    R->>DB: завершить claim и записать commit log, если задан
    R->>DB: COMMIT
    R-->>H: квитанция (callback'и — после физического COMMIT)
```

- `OperationRunner` владеет одной физической корневой транзакцией. Участник использует текущий `TransactionContext`
  и допущенное для него замыкание модулей. Контекст привязан к PDO и идентификатору транзакции верхнего уровня
  PostgreSQL: откат и новая транзакция на том же подключении его не «оживят».
- Сбалансированные вложенные savepoint разрешены, но тело обязано вернуться на исходную глубину. Дисбаланс проваливает
  всю попытку вместе с квитанцией и outbox.
- Callback'и выполняются после физического COMMIT. Внешние вызовы (драйвер, рендер, доставка) — только вне транзакции,
  после фиксации намерения (INV-03).
- Повтор только работы с базой разрешён для `40001`, `40P01` и `LockPlanChanged`; сеть в таком повторе никогда не
  повторяется. Число попыток — `billium.runner.max_attempts`. Перед повтором после `40001` и `40P01` исполнитель ждёт
  5–25 мс × номер попытки; `LockPlanChanged` повторяется сразу.
- Ограниченное ожидание блокировки (ключ идемпотентности, запечатывание сессии) ставит `lock_timeout` через
  `TransactionLockTimeout` и затем возвращает прежнее значение транзакции, поэтому настройка хоста действует для
  остальных блокировок команды.
- Исключение в `afterCommit` передаётся обработчику ошибок Laravel. Финансовый результат уже зафиксирован. Для надёжной доставки после сбоя используйте сохранённую строку outbox. При сохранённом отказе тело откатывается до savepoint, его callback не запускается. [Проверки savepoint и afterCommit](../../packages/core/tests/Feature/RunnerSavepointAfterCommitTest.php)
- Квитанции сохраняют вложенные формы JSON (включая `{}` и объекты с числовыми ключами) при хранении в JSONB и повторе.

## Типизированные участники

Участник получает возможность (capability) того же runner, подключения и транзакции и использует заранее объявленный
план. Он не становится вторым писателем и не создаёт вложенный экономический корень. `LedgerParticipants` объявляет
участников `recordObligation`, `declareSettlementIntent`, `issueInvoice` (с `legalDocumentRef`), `issueCreditNote`,
`adjustObligation` и `closeSettlementIntentNoEffect`; ни один не раскрывает SQL или подключение. Каждое событие feed
или дренирования — отдельная корневая транзакция; после блокировки Funds первого события захватить незапланированное
второе нельзя.

## Порядок блокировок

Источник порядка — `packages/core/src/Enums/Runner/LockRank.php`. Корневая транзакция берёт ранги строго по
возрастанию, внутри ранга id только растут. Claim — первая запись (insert, не блокировка строки). Funds — сначала id
платежей (сегмент 0), затем id customer credit (сегмент 1).

```mermaid
flowchart TD
  claim["10 Claim"] --> session["15 FinancialSession"]
  session --> installation["20 InstallationState"]
  installation --> admission["25 ModuleAdmission"]
  admission --> intent["27 IntentNamespace"]
  intent --> merchant["28 MerchantRevision"]
  merchant --> feed["30 FeedPartition"]
  feed --> usageseries["35 UsageSeries"]
  usageseries --> billing["40 BillingSchedule"]
  billing --> price["44 RatingPriceVersion"]
  price --> frontier["45 RatingFrontier"]
  frontier --> occurrence["50 BillingOccurrence"]
  occurrence --> dunning["60 DunningCase"]
  dunning --> settlement["65 SettlementIntent"]
  settlement --> obligation["70 Obligation"]
  obligation --> invoice["80 Invoice"]
  invoice --> funds["90 Funds"]
  funds --> charge["100 RootCharge"]
  charge --> child["110 ChildEffect"]
  child --> capacity["115 Capacity"]
  capacity --> attempt["120 Attempt"]
  attempt --> series["130 DocumentSeries"]
```

Правила:

- Порядок един для прикладных предварительных блокировок и защищённых процедур. Участник берёт только свои ранги и не
  переставляет их.
- Полный план объявляет все наборы строк **до** доменных блокировок. После блокировки данные перечитываются; если набор
  изменился — `LockPlanChanged` и новая попытка только с базой.
- `LockSet` проверяет ранг, продавца и окружение и возрастание id. Новый id в уже взятом ранге может только
  увеличиваться; нарушение — `LockOrderViolation`.

## Финансовая сессия

Исполнитель выбирает барьер по `OperationSpec.mode`. При разборе зависшей операции сначала установите режим корня и проверьте, мог ли он вообще ждать строки сессии.

| Режим | Что делает исполнитель |
| --- | --- |
| `Active`, `Recovery` | Берёт строку сессии `FOR SHARE`, проверяет допуск процесса к принятой эпохе и держит блокировку до фиксации. Участники наследуют контекст этого корня. |
| `Administrative` | Берёт общий барьер без токена финансовой записи. В этом режиме, например, меняется состояние модуля. |
| `SessionControl` | Команда сама блокирует строку сессии `FOR UPDATE` для открытия, активации или запечатывания. |
| `RawCustody` | Сохраняет сырое входящее свидетельство. Этот шаг возможен и после запечатывания, поскольку не применяет денежный результат. |

При передаче владения сначала закройте допуск и дождитесь ограниченного дренирования. `seal` берёт эксклюзивную блокировку и записывает `sealed`. При этом ранее отправленный внешнему провайдеру запрос всё ещё может завершиться. Правила нового допуска описаны в [восстановлении](../operations/restore.md), выбор барьера — в [FinancialMode](../../packages/core/src/Enums/Runtime/FinancialMode.php).

`billium_money_commit_log` вставляется без явной блокировки и служит диагностикой; `max(commit_no)` не доказывает
свежесть бэкапа (INV-03, INV-08).

## Права рабочей роли

Рабочей роли выдаются `SELECT` на защищённые таблицы ledger и `EXECUTE` на функции, которые меняют эти таблицы. Роль владельца миграций применяется отдельно. Процедуры повторно берут объявленные строки в том же порядке (блокировки runner
реентерабельны), проверяют счёт, валюту, ёмкость и отмены и атомарно меняют счётчики и журнал. Функции
`SECURITY DEFINER` принадлежат владельцу миграций, имеют безопасный `search_path` (`pg_catalog, pg_temp`),
квалифицированные идентификаторы и ограниченный `EXECUTE`. Привилегированный DBA или владелец схемы вне этой гарантии.
Подробнее о ролях — [развёртывание](../operations/deployment.md).

При раздельных ролях `billium.connection = null` выбирает подключение хоста по умолчанию (рабочая роль); его нужно
настроить до загрузки приложения. Платформа запоминает имя до того, как `packman:schema:migrate --database=billium_owner` временно
меняет подключение Laravel по умолчанию, поэтому миграции выдают права именно рабочей роли.

## Переходы модулей

Для `recovery_only` и `retired` привяжите `Billium\Core\Contracts\Modules\ModuleTransitionEvidence` к читателю
модуля-владельца (или к диспетчеру таких читателей). Платформа вызывает его после эксклюзивной блокировки всех
затронутых строк модулей, включая владельцев, изменённых каскадом. Читатель обязан получить или проверить все факты в
текущей транзакции, установке и поколении контекста; писатели этих фактов участвуют в барьере допуска модуля. При
неполных, устаревших или непроверяемых свидетельствах читатель возвращает `null`. Без привязанного читателя переход
отклоняется с `evidence_unavailable`; число запросов и `evidenceRef` сами по себе переход не разрешают. Повтор
зафиксированной квитанции перехода новых чтений не требует. См. [жизненный цикл модулей](../operations/module-lifecycle.md).

## Проверки на PostgreSQL

Обозначения INV в таблице соответствуют [реестру требований](../../specs/requirements.json). Для проверки изменения выберите тест по гарантии, которую затрагивает команда.

| Правило | Как обеспечено | Тесты |
|:--|:--|:--|
| INV-01 один писатель | типизированные участники, владение таблицами, защищённые права | `packages/core/tests/Feature/ParticipantContextIsolationTest.php`, `packages/core/tests/Arch/TableOwnershipTest.php`, `packages/core/tests/Feature/RuntimeRoleGrantsTest.php` |
| INV-05 ключ + digest | первая запись — UNIQUE claim, savepoint | `packages/core/modules/platform/tests/Concurrency/IdempotencyClaimConcurrencyTest.php` |
| INV-06 суммы | журнал материальных ревизий, присваивание, экономический digest | `packages/core/modules/ledger/tests/Concurrency/ObservationPartitionTest.php`, `…/Concurrency/RefundBaseTest.php`, `…/Feature/ObservationMaterialDigestTest.php` |
| INV-08 граница квитанции | охрана и фронтир отдельно от экономического применения | `packages/core/modules/ledger/tests/Feature/ObservationIdempotencyTest.php`, `packages/core/modules/platform/tests/Feature/InboxSourceIsolationTest.php` |
| INV-09 сохранение сумм | счётчики распределений, платежей и кредитов меняют только процедуры | `packages/core/modules/ledger/tests/Concurrency/AllocationBackstopTest.php`, `…/AllocationSamePaymentTest.php`, `…/AllocationCreditNoteTest.php` |
| INV-12 неизменные условия | guard в базе + процедура корректировки | `packages/core/modules/ledger/tests/Schema/LedgerBackstopTest.php` |
| INV-13 заморозка выставленного | guard в базе, участник выставления | `packages/core/modules/ledger/tests/Schema/LedgerBackstopTest.php`, `…/Concurrency/InvoiceIssueMetadataTest.php` |
| INV-14 область и счёт | составные FK + проверки области в процедурах | `packages/core/modules/ledger/tests/Concurrency/CrossSellerAllocationTest.php`, `…/Feature/AllocationAccountIsolationTest.php` |
| Печать сессии | барьер shared/exclusive, допуск по epoch | `packages/core/modules/platform/tests/Concurrency/FinancialSessionSealTest.php`, `packages/core/tests/Drill/LedgerOnlyRestoreAdmissionTest.php` |
| Фактическое и применённое | наблюдённые факты, ограниченная проекция, удержание | `packages/core/modules/ledger/tests/Feature/ExceptionalExposureTest.php` |
| Участники в том же корне | capability того же корня + плановые блокировки | `packages/core/tests/Feature/ParticipantContextIsolationTest.php`, `packages/core/tests/Feature/CorrectionParticipantTest.php` |
| Обновление схемы | совместимый expand, прерванное заполнение, отдельная валидация | `packages/core/tests/Drill/RollingUpgradeTest.php` |

```bash
php scripts/db/preflight.php
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/ledger/tests/Concurrency
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/platform/tests/Concurrency
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/tests/Drill/RollingUpgradeTest.php
```

Транзакции PostgreSQL и процессы в этих тестах реальные; допуск, полномочия хоста и поколения rolling-учений —
тестовые двойники. Тесты не удостоверяют живой вывод полномочий, возможности PSP и задержку печати в бою.
