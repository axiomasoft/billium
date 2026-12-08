# Учёт предоплаты в PHP

У клиента есть предоплата 60,00 USD и обязательство на 49,00 USD. Проведём погашение и прочитаем долг заново. Для этого примера достаточно `platform` и `ledger`; он воспроизводит [интеграционный тест встроенного режима](../../packages/core/tests/Integration/CommercialEmbeddedAllocationTest.php).

## Подготовить контекст

Завершите [установку](installation.md) и активируйте финансовую сессию в тестовом окружении. Свяжите в контейнере Laravel `Billium\Core\Contracts\Runtime\CallerContext` с адаптером аутентификации приложения. В примере он возвращает продавца `seller-a`, окружение `test`, идентификатор установки из конфигурации и идентификатор действующего пользователя. Продавца и полномочия определяет хост до вызова Billium. Идентификаторы из тела команды только выбирают объект в этой области.

## Записать долг и предоплату

Выполняйте каждую команду из приложения за пределами открытой транзакции. У каждой самостоятельной записи свой постоянный ключ. Пример предполагает, что хост уже подтвердил основание долга и факт предоплаты.

```php
use Billium\Contracts\Data\Money;
use Billium\Ledger\Contracts\Ledger;
use Billium\Ledger\Contracts\LedgerQueries;
use Billium\Ledger\Data\Allocations\Allocate;
use Billium\Ledger\Data\Credits\RecordCustomerCredit;
use Billium\Ledger\Data\Obligations\RecordObligation;
use Billium\Ledger\Data\Runtime\BillingAccountScope;

$ledger = app(Ledger::class);
$scope = new BillingAccountScope('seller-a', 'test', 'account-10');
$charge = Money::parse('49.00', 'USD');
$termsDigest = 'sha256:'.hash('sha256', 'subscription:standard:v1');

$ledger->recordObligation(new RecordObligation(
    commandKey: 'order-10:debt',
    scope: $scope,
    obligationRef: 'obligation-10',
    basisRef: 'order-10',
    customerRef: 'customer-1',
    componentRef: 'subscription',
    money: $charge,
    termsDigest: $termsDigest,
))->orThrow();

$ledger->recordCustomerCredit(new RecordCustomerCredit(
    commandKey: 'prepayment-8:record',
    scope: $scope,
    creditRef: 'credit-8',
    sourceRef: 'prepayment-8',
    money: Money::parse('60.00', 'USD'),
))->orThrow();
```

## Распределить средства и проверить результат

Продолжите в том же PHP-контексте. Передаём ссылку на клиентский кредит как источник денег и ссылку на обязательство как цель погашения.

```php
$allocation = new Allocate(
    commandKey: 'order-10:apply-credit-8',
    scope: $scope,
    allocationRef: 'allocation-10',
    obligationRef: 'obligation-10',
    money: $charge,
    customerCreditRef: 'credit-8',
);
$first = $ledger->allocate($allocation)->orThrow();
$repeat = $ledger->allocate($allocation)->orThrow();
$debt = app(LedgerQueries::class)->obligation('obligation-10');

assert($first->receiptClass === 'ledger.allocation');
assert($repeat->replayed && $repeat->receiptId === $first->receiptId);
assert($debt['open']['amount'] === '0.00');
```

Долг погашен, остаток кредита составляет 11,00 USD. Повтор вернул квитанцию исходного распределения. Внешнее списание для этой операции не требуется. При потере ответа воспроизведите исходную команду с сохранёнными идентификаторами и содержимым.

## Если выполнение прервалось между командами

Запись обязательства, зачисление предоплаты и распределение фиксируются по отдельности. Например, процесс может завершиться сразу после зачисления 60,00 USD. В этот момент предоплата уже учтена, но обязательство всё ещё открыто на 49,00 USD.

Храните в приложении исходные ключи и данные каждого шага. При возобновлении повторите шаг с неизвестным результатом под прежним ключом с прежним содержимым. После подтверждения выполните распределение и прочитайте открытый остаток. Если потерялся только ответ распределения, повторите `allocate($allocation)`, как в примере. Сохранённое бизнес-отклонение также будет воспроизведено при повторе. Возможность исправить и отправить команду определяется кодом ошибки и политикой квитанции.

## Обработка отказов

Команда возвращает `StoredOutcome` с `accepted`, телом квитанции или сохранённой бизнес-ошибкой. В примере `orThrow()` превращает такой отказ в `ProblemException`. Ошибки допуска и временная недоступность также могут прервать сам вызов до получения квитанции.

| Код | Действие приложения |
| --- | --- |
| `billium.idempotency.conflict` | Сопоставить содержимое команды с исходным намерением. Изменение суммы под тем же ключом недопустимо |
| `billium.key.expired` | Уточнить исход по сохранённой идентичности. Истечение горизонта поиска ключа не подтверждает отсутствие эффекта |
| `billium.auth.denied` | Проверить контекст вызывающего и его полномочия |
| `billium.money.scale_invalid` | Проверить валюту и строковую запись суммы |
| `billium.recovery.required` | Определить по операции, требуется ли восстановление установки, данных потребителя или курсора |

[Полный реестр ошибок](../contracts/problem-codes.md) · [Поля ответов ledger](../contracts/ledger-queries.md)

## Консольные команды

После запуска приложения организуйте периодическую работу. Команды relay обслуживают публикации событий и внутренние команды отдельно. Дренирование обрабатывает отложенные наблюдения, а сверка возвратов записывает обнаруженные расхождения. Интервалы ниже — пример для планировщика Laravel.

```php
use Illuminate\Support\Facades\Schedule;

Schedule::command('billium:outbox:relay')->everyMinute()->withoutOverlapping();
Schedule::command('billium:outbox:relay --commands')->everyMinute()->withoutOverlapping();
Schedule::command('billium:ledger:drain-parked')->everyFiveMinutes()->withoutOverlapping();
Schedule::command('billium:ledger:reconcile-refunds')->hourly()->withoutOverlapping();
```

Очистку `billium:outbox:prune` планируйте после настройки срока хранения. Для выполнения платежей хост отдельно запускает `AttemptWorker`. [Доставка и очистка](../operations/outbox-feed.md) · [Исполнение платежей](../operations/execution.md) · [Взыскание](../operations/collection.md)
