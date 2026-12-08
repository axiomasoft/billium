# HTTP API Billium v1

Начните с `GET /billium/v1/capabilities`. Клиент получает ревизию и хеш спецификации, доступные схемы команд и ответов, версии модулей, поддерживаемые платёжные действия и лимиты тела запроса. Для выбора между ревизиями, входными схемами usage и версиями стратегий rating используйте `GET /billium/v1/capabilities/v2`. Проверьте поддержку нужного действия до создания намерения. Хост отдельно проверяет полномочия для каждого запроса. [Подключение сервера](../guide/server.md) · [OpenAPI](../../specs/server/openapi.v1.json)

## Отправка команды

Отправляйте JSON в UTF-8 с `Content-Type: application/json`. В capabilities поле `limits.maxBodyBytes` указывает предел размера тела в байтах, а `limits.maxDepth` учитывает каждый вложенный объект или массив, включая корневой. При значении 1 допустим только корневой объект со скалярными полями. Идентификаторы установки, окружения и продавца в теле должны соответствовать аутентифицированному контексту и продавцу в пути. Для наблюдения требуется также разрешение хоста на источник и партицию.

У команды с `commandKey` заголовок `Idempotency-Key` необязателен. Если он передан, требуется ровно одно значение, совпадающее с ключом в теле. Для `usage.fact.v2` ожидаемое значение заголовка — `source:factId:revision`. У остальных сообщений без `commandKey` опускайте заголовок. Это относится, в частности, к наблюдению с `eventId` и к подтверждению `billium.feed.bootstrap_ack.v1`. Лишнее поле закрытой команды или несоответствие ключей даёт `billium.validation.invalid`.

После тайм-аута сохраните исходное тело и ключ. Найдите квитанцию или состояние операции по её ссылке. Если сервер уже принял команду, новый ключ может обозначить другое намерение. Формы сообщений и правила проверки digest приведены в [протоколе](billium-contracts-v1.md).

После обновления клиента или возможностей сервера не пересобирайте принятую команду или команду с неизвестным исходом
в новую версию схемы под тем же ключом. Если исходную схему больше нельзя отправить, ищите исходную квитанцию или
состояние операции. Если ключ уже связан с сохранённой квитанцией в той же области, другой digest даст конфликт.
При `receipt: none` ориентируйтесь также на `sameKey` и код ошибки: исправление envelope допустимо при откатившемся claim.

## Маршруты и ответы

Таблица показывает набор маршрутов для поддерживаемых конфигураций. Доступность действия на конкретной установке проверяйте по capabilities. Например, `payment.cancel` останавливает новую отправку, а для освобождения авторизации провайдера есть отдельное действие `payment.void_authorization`.

<!-- billium-routes:start -->
| Метод | Путь | Действие | Запрос | Результат | Успех | Примечание |
|:--|:--|:--|:--|:--|:--|:--|
| GET | `/billium/live` | `health.live` | — | — | 200 | — |
| GET | `/billium/ready` | `health.ready` | — | — | 200, 503 | — |
| GET | `/billium/v1/capabilities` | `capabilities.read` | — | `billium.capabilities.v1` | 200 | — |
| GET | `/billium/v1/capabilities/v2` | `capabilities.read` | — | `billium.capabilities.v2` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/payments/execute` | `payment.execute` | `payment.execute.v1` | `payment.admission.v1` | 202, 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/payments/refund` | `payment.refund` | `payment.refund.v1` | `payment.admission.v1` | 202, 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/payments/authorize` | `payment.authorize` | `payment.authorize.v1` | `payment.admission.v1` | 202, 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/payments/capture` | `payment.capture` | `payment.capture.v1` | `payment.admission.v1` | 202, 200 | дочерний исход `payment.effect.outcome.v1` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/void-authorization` | `payment.void_authorization` | `payment.void_authorization.v1` | `payment.admission.v1` | 202, 200 | дочерний исход `payment.effect.outcome.v1` |
| POST | `/billium/v1/sellers/{sellerRef}/operations/{operationRef}/cancel` | `payment.cancel` | `payment.cancel.v1` | `payment.admission.v1` | 202, 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/operations/find` | `payment.find` | `payment.find.v1` | `payment.find.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/obligations/prepare` | `obligation.prepare` | `obligation.prepare.v1` | `billium.command_receipt.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/occurrences/ensure` | `occurrence.ensure` | `occurrence.ensure.v1` | `billium.command_receipt.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/collection/authorize` | `collection.authorize` | `collection.authorize.v1` | `billium.command_receipt.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/observations` | `payment.observe` | `payment.observation.v1` | `ledger.allocation_receipt.v1` | 200, 202 | Источник и партиция должны соответствовать полномочиям отправителя. 202 → `ledger.observation_custody.v1` |
| POST | `/billium/v1/sellers/{sellerRef}/usage/facts` | `usage.accept` | `usage.fact.v1` | `usage.receipt.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/usage/facts/v2` | `usage.accept.v2` | `usage.fact.v2` | `usage.receipt.v2` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/allocations/reallocate` | `allocation.reallocate` | `allocation.reallocate.v1` | `ledger.allocation_receipt.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/queries` | `ledger.query` | `billium.query.v1` | — | 200 | paymentStatus→`ledger.payment_status.v1`, dueObligations→`ledger.due_obligations.v1`, obligation→`ledger.obligation.v1`, invoice→`ledger.invoice.v1`, allocationByOperation→`ledger.allocations.v1`, refundAuthorization→`ledger.refund_authorization.v1`. readRender доступен через PHP |
| POST | `/billium/v1/sellers/{sellerRef}/receipts/find` | `receipt.find` | `receipt.find.v1` | `receipt.find.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/feed/open` | `feed.open` | `billium.feed.open.v1` | `billium.feed.selection.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/feed/read` | `feed.read` | `billium.feed.read.v1` | `billium.feed.page.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/feed/bootstrap` | `feed.bootstrap` | `billium.feed.bootstrap_request.v1` | `billium.feed.bootstrap.v1` | 200 | — |
| POST | `/billium/v1/sellers/{sellerRef}/feed/bootstrap/ack` | `feed.bootstrap.ack` | `billium.feed.bootstrap_ack.v1` | — | 204 | — |
<!-- billium-routes:end -->

Запросы к ledger используют общий маршрут `queries`. Вид результата определяется полем `query`. Рендер юридического документа доступен через PHP. [Селекторы и формы ответов ledger](ledger-queries.md)

У наблюдения возможны два успешных ответа. При применении сервер возвращает квитанцию. При разрыве последовательности или ожидании зависимости он может вернуть HTTP 202 с `ledger.observation_custody.v1`. Сохраните этот статус до получения результата применения.

Для подписки закрепите выбор событий через `feed/open`. При восстановлении проверьте snapshot и атомарно сохраните его вместе с `nextCursor`. До истечения lease отправьте `subscriptionRef`, `selectionDigest`, `leaseRef` и `snapshotDigest` в `feed/bootstrap/ack`. После HTTP 204 читайте следующие страницы с сохранённого курсора, пока позиция доступна в истории. [Восстановление подписки](../operations/outbox-feed.md)

## Ошибки HTTP

Сервер возвращает `application/problem+json`. Для решения о повторе проверяйте `code`, `retryable`, `sameKey` и `receipt`. Если при обращении к объекту доменный код сообщает `billium.reference.unknown`, HTTP-фасад возвращает 403 с `billium.auth.denied` и `receipt: none`, чтобы не раскрывать существование объекта другого продавца. Один HTTP-статус объединяет несколько причин. Например, конфликт идентичности и превышение доступной суммы возврата требуют разных действий. [Действия клиента по коду](problem-codes.md)

<!-- billium-problem-http:start -->
| Код | HTTP | Категория | Повторяемо | Тот же ключ | Receipt |
|:--|--:|:--|:--|:--|:--|
| `billium.validation.invalid` | 400 | validation | нет | да | none |
| `billium.schema.unsupported` | 400 | schema | нет | да | none |
| `billium.money.scale_invalid` | 400 | money | нет | да | none |
| `billium.money.currency_mismatch` | 400 | money | нет | да | none |
| `billium.auth.denied` | 403 | auth | нет | да | none |
| `billium.idempotency.conflict` | 409 | idempotency | нет | нет | none |
| `billium.idempotency.in_flight` | 503 | idempotency | да | да | none |
| `billium.key.expired` | 410 | key | нет | нет | none |
| `billium.recovery.required` | 423 | recovery | нет | да | none |
| `billium.lookup.unavailable` | 503 | lookup | да | да | none |
| `billium.refund.capacity_exceeded` | 409 | refund | нет | нет | stored |
| `billium.operation.not_cancellable` | 409 | operation | нет | нет | stored |
| `billium.observation.parked` | 409 | observation | да | да | none |
| `billium.observation.conflict` | 409 | observation | нет | нет | stored |
| `billium.usage.conflict` | 409 | usage | нет | нет | none |
| `billium.policy.unknown` | 409 | policy | нет | нет | stored |
| `billium.invoice.frozen` | 409 | invoice | нет | нет | stored |
| `billium.allocation.reallocation_required` | 409 | allocation | нет | нет | stored |
| `billium.installation.quarantined` | 423 | installation | нет | да | none |
| `billium.transport.unavailable` | 503 | transport | да | да | none |
| `billium.allocation.exceeds_open` | 409 | allocation | нет | нет | stored |
| `billium.allocation.exceeds_available` | 409 | allocation | нет | нет | stored |
| `billium.invoice.transition_invalid` | 409 | invoice | нет | нет | stored |
| `billium.capability.unsupported` | 409 | capability | нет | да | none |
| `billium.capture.capacity_exceeded` | 409 | capture | нет | нет | stored |
| `billium.authorization.capacity_exceeded` | 409 | authorization | нет | нет | stored |
| `billium.operation.financial_hold` | 409 | operation | нет | нет | stored |
| `billium.lookup.ambiguous` | 409 | lookup | нет | да | none |
| `billium.module.unavailable` | 409 | module | нет | да | none |
| `billium.auth.unauthenticated` | 401 | auth | нет | да | none |
<!-- billium-problem-http:end -->

## Имена маршрутов Laravel

Имена нужны при интеграции в хост и для проверки реестра маршрутов после установки. Пробы `/billium/live` и `/billium/ready` отвечают без тела. Для диагностики недоступного воркера используйте [руководство по эксплуатации сервера](../operations/server.md).

<!-- billium-installed:start -->
| Метод | Путь host | Route name |
|:--|:--|:--|
| GET | `/billium/live` | `billium.server.live` |
| GET | `/billium/ready` | `billium.server.ready` |
| GET | `/billium/v1/capabilities` | `billium.server.capabilities` |
| GET | `/billium/v1/capabilities/v2` | `billium.server.capabilities.v2` |
| POST | `/billium/v1/sellers/{sellerRef}/queries` | `billium.server.ledger.query` |
| POST | `/billium/v1/sellers/{sellerRef}/observations` | `billium.server.ledger.observations` |
| POST | `/billium/v1/sellers/{sellerRef}/allocations/reallocate` | `billium.server.ledger.reallocate` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/execute` | `billium.server.execution.execute` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/authorize` | `billium.server.execution.authorize` |
| POST | `/billium/v1/sellers/{sellerRef}/operations/{operationRef}/cancel` | `billium.server.execution.cancel` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/refund` | `billium.server.execution.refund` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/capture` | `billium.server.execution.capture` |
| POST | `/billium/v1/sellers/{sellerRef}/payments/void-authorization` | `billium.server.execution.void-authorization` |
| POST | `/billium/v1/sellers/{sellerRef}/operations/find` | `billium.server.execution.find` |
| POST | `/billium/v1/sellers/{sellerRef}/obligations/prepare` | `billium.server.rating.prepare` |
| POST | `/billium/v1/sellers/{sellerRef}/occurrences/ensure` | `billium.server.schedule.ensure` |
| POST | `/billium/v1/sellers/{sellerRef}/collection/authorize` | `billium.server.collection.authorize` |
| POST | `/billium/v1/sellers/{sellerRef}/usage/facts` | `billium.server.usage.accept` |
| POST | `/billium/v1/sellers/{sellerRef}/usage/facts/v2` | `billium.server.usage.accept.v2` |
| POST | `/billium/v1/sellers/{sellerRef}/receipts/find` | `billium.server.receipts.find` |
| POST | `/billium/v1/sellers/{sellerRef}/feed/open` | `billium.server.feed.open` |
| POST | `/billium/v1/sellers/{sellerRef}/feed/read` | `billium.server.feed.read` |
| POST | `/billium/v1/sellers/{sellerRef}/feed/bootstrap` | `billium.server.feed.bootstrap` |
| POST | `/billium/v1/sellers/{sellerRef}/feed/bootstrap/ack` | `billium.server.feed.bootstrap.ack` |
<!-- billium-installed:end -->
