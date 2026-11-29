# Архитектура пакетов и путь команды

Приложение получает интерфейсы Billium из контейнера Laravel. Ядро собирает активные модули, открывает корневые транзакции и предоставляет участникам общий контекст. Формат денег, идентичности и конверты вынесены в отдельные контракты. Это позволяет клиенту подготовить команду на Dart, а серверу проверить и применить её в PHP.

## Направление зависимостей кода

| Каталог | За какую границу отвечает |
| --- | --- |
| [contracts](../../packages/contracts) и [contracts-dart](../../packages/contracts-dart) | Оба кодека читают один формат сообщений. [Пример команды списания](../contracts/examples/payment-execute.json) · [Пример метрики с атрибуцией и коррекциями](../contracts/examples/usage-metric.json) |
| [core](../../packages/core) | Корень композиции, `OperationRunner`, проверка конфигурации, каталог модулей и потоки миграций. |
| [core/modules](../../packages/core/modules) | Восемь модулей со своими интерфейсами, хранилищами и сервис-провайдерами. |
| [server](../../packages/server) | Доставка HTTP/JSON, контекст запроса, преобразование команд и ошибок. Вызов из PHP может идти непосредственно в API модуля. |
| [testkit](../../packages/testkit) | Тестовые реализации полномочий и драйверов для сценариев установки, отправки и восстановления. |

При загрузке `BilliumCoreServiceProvider` получает активные плагины через `PluginInspector`. Без активного плагина platform регистрация модулей завершается сразу. Если platform активен, провайдер регистрирует его первым, затем регистрирует провайдеры остальных активных модулей. Для execution он дополнительно проверяет допустимость композиции. Список пакетов в Composer показывает доступный код. Список зависимостей, нужных для запуска модуля, задаёт его дескриптор. [Сервис-провайдер](../../packages/core/src/BilliumCoreServiceProvider.php) · [Граф запуска и обязательные порты](modules.md)

## Путь одной команды

```mermaid
sequenceDiagram
    participant H as Laravel-хост
    participant F as LedgerFacade
    participant R as DatabaseOperationRunner
    participant C as RecordObligationCommand
    participant DB as PostgreSQL
    H->>F: recordObligation(RecordObligation)
    F->>R: run(OperationSpec, closure)
    R->>DB: BEGIN, установить контекст, зарезервировать ключ
    alt Ключ и digest уже обработаны
        R->>DB: COMMIT
        R-->>F: сохранённый StoredOutcome
    else Новая команда
        R->>DB: проверить допуск сессии и модулей
        R->>C: execute(TransactionContext, command)
        C->>DB: через LedgerRepository вызвать billium_record_obligation
        opt Впервые записан этот basis
            C->>DB: через Outbox записать obligation.created.v1
        end
        C-->>R: LedgerReceipt
        R->>DB: сохранить исход, записать commit log, COMMIT
        R-->>F: StoredOutcome
    end
    F-->>H: исход команды
```

1. [LedgerFacade](../../packages/core/modules/ledger/src/Internal/LedgerFacade.php) формирует спецификацию операции. [DatabaseOperationRunner](../../packages/core/src/Internal/Runner/DatabaseOperationRunner.php) сверяет продавца и окружение с контекстом вызывающего. В транзакции он задаёт контекст RLS и резервирует ключ идемпотентности. При совпадении ключа и digest он может вернуть прежний исход ещё до допуска к новой записи.
2. [LedgerRepository](../../packages/core/modules/ledger/src/Internal/Repositories/LedgerRepository.php) проверяет принадлежность контекста, класс операции, финансовую сессию и аргументы. SQL получает область записи из проверенного контекста и DTO. Деньги записывает функция владельца таблиц.
3. [RecordObligationCommand](../../packages/core/modules/ledger/src/Internal/Commands/RecordObligationCommand.php) получает квитанцию репозитория. Повтор с другим ключом, но тем же основанием и содержимым, может дойти до SQL. В этом случае квитанция помечена как повтор, и обработчик пропускает запись события. [Тест обоих видов повтора](../../packages/core/modules/ledger/tests/Commands/ObligationCommandsTest.php)

### Что происходит при отказе

Тело команды работает под savepoint. При ошибке с политикой `stored` и зарезервированном ключе исполнитель откатывает тело, сохраняет отказ и завершает транзакцию. При прочих исключениях исполнитель откатывает попытку целиком. Тот же исполнитель может повторить работу с БД при смене набора блокируемых строк, deadlock или ошибке сериализации. Поэтому вызовы платёжного драйвера и рендерера выполняются за границей этого тела. [Транзакции и блокировки](locking.md) · [Схемы исполнения, рендеринга и доставки](flows.md)

## Где проходит граница изменения

| Что меняется | Где искать реализацию и проверку |
| --- | --- |
| Владение таблицей, SQL-функция, права рабочей роли | [Потоки SQL](../../packages/core/database/migrations), [схема и права](data-model.md) |
| Тарификация использует потребление или передаёт начисление в ledger | [Адаптеры rating](../../packages/core/modules/rating/src/Internal/Adapters), [правила тарификации](commercial-modules.md) |
| Несколько модулей должны зафиксировать одну денежную операцию | [Контракт участников ledger](../../packages/core/modules/ledger/src/Contracts/LedgerParticipants.php), [участники транзакции](locking.md#типизированные-участники) |
| После фиксации нужно опубликовать результат или обработать повтор доставки | [Код platform](../../packages/core/modules/platform/src/Internal), [outbox и feed](../operations/outbox-feed.md) |
| Меняются JSON или коды ошибок | [Спецификация и генерация](contracts-spec.md), [публичный контракт](../contracts/billium-contracts-v1.md) |

У каждого пакета есть манифест публичных сигнатур. В нём можно проверить слой типа (API или SPI), параметры и тип результата, например у ledger. При изменении внутренней реализации начните с теста на нужный эффект. [Манифест ledger](../../packages/core/modules/ledger/resources/contracts/php-api.json) · [Проверка границ модулей](../../packages/core/tests/Arch/ModuleBoundariesTest.php)

## Точки входа по операциям

| Вопрос при изменении кода | Интерфейс | Какой тест открыть первым |
| --- | --- | --- |
| Кто записывает новое обязательство и что произойдёт при повторе? | [Ledger](../../packages/core/modules/ledger/src/Contracts/Ledger.php) | [Повтор по ключу команды и по основанию долга](../../packages/core/modules/ledger/tests/Commands/ObligationCommandsTest.php) |
| Почему в ledger виден платёж, но часть денег ещё недоступна для распределения? | [LedgerQueries](../../packages/core/modules/ledger/src/Contracts/LedgerQueries.php) | [Раздельные проекции и удержания](../../packages/core/modules/ledger/tests/Feature/PaymentProjectionQueryTest.php) |
| Как завершается окно учёта потребления и что делать с поздней коррекцией? | [AggregationService](../../packages/core/modules/usage/src/Contracts/AggregationService.php) | [Фиксация агрегата и новая ревизия окна](../../packages/core/modules/usage/tests/Feature/AggregationFreezeTest.php) |
| Что откатится, если расчёт цены прошёл, а запись долга оборвалась? | [RatingBooking](../../packages/core/modules/rating/src/Contracts/RatingBooking.php) | [Откат основания, обязательства, квитанции и события](../../packages/core/modules/rating/tests/RatingBookingParticipantAtomicityTest.php) |
| Как ledger получит исход платежа, если подтверждение доставки потерялось? | [PaymentObservationSink](../../packages/core/modules/execution/src/Contracts/PaymentObservationSink.php) | [Повтор доставки после фиксации получателем](../../packages/core/modules/execution/tests/Concurrency/OutcomeDeliveryTest.php) |
| Может ли событие пережить откат самой операции? | [Outbox](../../packages/core/modules/platform/src/Contracts/Outbox/Outbox.php) | [Совместная фиксация события и состояния](../../packages/core/modules/platform/tests/Feature/OutboxRecordTest.php) |
| В каких случаях API вправе сообщить об отсутствии квитанции? | [ReceiptAbsenceAuthority](../../packages/core/modules/platform/src/Contracts/Idempotency/ReceiptAbsenceAuthority.php) | [Ответы с доказательством отсутствия и без него](../../packages/server/tests/Feature/ReceiptMappingTest.php) |
