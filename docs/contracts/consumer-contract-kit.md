# Проверка совместимости внешнего клиента

Запустите один и тот же набор сценариев для эталонного адаптера и для адаптера вашего приложения. Раннер проверяет, как клиент сохраняет исходную команду, восстанавливает подписку и учитывает один экономический эффект при повторных доставках. Результат относится к указанным в отчёте версиям пакетов и среде исполнения. [Векторы сценариев](../../fixtures/integration/consumer/vectors) · [Протокол раннера](../../conformance/consumers/bridge)

Отдельно укажите источник полномочий (`authoritySource`), исполнителя платежей (`executionProfile`) и поставку клиентского пакета (`packageDelivery`). При смене маршрута новые намерения могут перейти другому исполнителю. Поиск неизвестного исхода и возврат идут к исполнителю исходной операции.

## Протокол адаптера (`billium.consumer.bridge.protocol.v1`)

Схема — `fixtures/integration/consumer/schema/protocol.json`. Адаптер потребителя — отдельный процесс ОС (или удалённый
endpoint за тонкой CLI-обёрткой), общающийся JSON-Lines через `stdin`/`stdout`:

```mermaid
sequenceDiagram
    participant R as Раннер
    participant C as Адаптер потребителя
    R->>C: start (boundary, producerUrl, workDir)
    C-->>R: ready (adapter, версии, хеши, supportedOps, paidPspEffect=false)
    loop шаги CT-01…CT-20
        R->>C: step (http_command, feed_tail_sync, …)
        C-->>R: result
    end
    R->>C: stop
```

1. Раннер посылает `start` (`boundary`: `double | loopback | external-runtime`, `producerUrl`, `workDir`).
2. Потребитель отвечает `ready` с `adapter`, `adapterVersion`, `commitHash`, `packageHash`, `specRevision`, `specHash`,
   `deliveryProfile`, `supportedOps` и `paidPspEffect: false`.
3. Раннер выполняет шаги `step` (`http_command`, `replay_prepared`, `preflight_command`, `feed_bootstrap_and_ack`,
   `feed_tail_sync`, `accounting_consume_events`, `host_provisioning_drill`, `archive_decode_matrix`) и сверяет
   `result` с `fixtures/integration/consumer/vectors/CT-01.json` … `CT-20.json`.
4. Раннер посылает `stop`.

## Feed, bootstrap и зафиксированный курсор

Сохраняйте согласованную пару из состояния потребителя и курсора. Последовательность одинакова при первой загрузке и восстановлении:

1. **Явный пин каталога (`feed/open`)**: закрепить `eventContractRevision`, `envelopeSchemas` и `eventTypes`
   (`selectionMode = explicit`). Включение новых модулей в Billium не меняет существующий `selectionDigest`; смена
   выбранных типов требует новой подписки, а не переиспользования курсора.
2. **Сертифицированный snapshot и lease (`feed/bootstrap`)**: зарезервировать `leaseRef` под барьером retention outbox,
   проверить `snapshotDigest` по области, выборке, элементам и `nextCursor` и идемпотентно применить элементы по
   экономической идентичности (`aggregateRef`, `aggregateRevision` / `sourceFactRef`).
3. **Атомарная фиксация курсора до ack lease (`feed/bootstrap/ack`)**: сохранить решения по элементам и
   `committedCursor` атомарно до подтверждения `leaseRef` + `snapshotDigest` (`204`).
4. **Непрерывный хвост и граница retention (`feed/read`)**: монотонно продвигать `committedCursor` по пустым
   отфильтрованным страницам (`CT-09`). Если очистка outbox сдвинула watermark retention за устаревший незакреплённый
   курсор, Billium отвечает `423 billium.recovery.required` (никогда не пустым `200` или `absent`) и требует повторного
   bootstrap (`CT-18`). Разрывы последовательности в партициях наблюдений паркуются (`parked_gap`), а смена
   происхождения переводит партицию в `recovery_required` до принятия `BootstrapPartition` (`CT-08`).

Подробнее — [outbox и feed](../operations/outbox-feed.md).

## Матрица случаев (`CT-01…CT-20`)

| Случай | Проверяемый инвариант |
|:--|:--|
| `CT-01` | Повтор или потерянный ответ `202 CommandAccepted` воспроизводит точные подготовленные байты и `commandKey` при одном вызове PSP |
| `CT-02` | Тот же `commandKey` с изменённой полезной нагрузкой — `409 billium.idempotency.conflict`; существующая квитанция заново проверяет авторизацию (`403` для отозванного или чужого вызывающего, `receipt: none`) |
| `CT-03` | Неподдерживаемая major-версия команды (`payment.execute.v2`) и неизвестные поля закрытых команд отклоняются до отправки и на входе сервера (`400`) |
| `CT-04` | Кумулятивные суммы `payment.observation.v1` (`30.00` → `60.00`) присваиваются, а не складываются; повторные callback сохраняют стабильную квитанцию |
| `CT-05` | Устаревший исход вне порядка не понижает суммы; возврат, пришедший раньше списания, паркуется по зависимости и дренируется до `refunded = 30.00` |
| `CT-06` | Гонка возвратов нескольких процессов на PostgreSQL соблюдает `amount <= captured − confirmed − reserved` (`409 billium.refund.capacity_exceeded`, ноль переплаты) |
| `CT-07` | Списание `100.00` с кумулятивным `refundedTotal = 30.00` и отдельным наблюдением возврата `30.00` дают канонический `refunded = 30.00`, а не `60.00` (`INV-06`) |
| `CT-08` | Разрыв последовательности партиции наблюдений паркуется (`parked_gap`) без преждевременной проекции; изменённый `sourceLineage` переводит в `recovery_required` и восстанавливается через `BootstrapPartition` |
| `CT-09` | Падение `feed/bootstrap` + `feed/read` до фиксации курсора воспроизводит `snapshot + tail` со стабильной экономической идентичностью и без повторных эффектов у потребителя |
| `CT-10` | Два продавца с одинаковыми `operationRef`, `intentRef` и `obligationRef` строго изолированы; чужие чтения и записи отклоняются без раскрытия существования |
| `CT-11` | Переключение маршрута мерчанта по умолчанию (`stop_new` → `replacement`) и ротация учётных данных сохраняют исходный счёт мерчанта для lookup и возврата |
| `CT-12` | Транспортный ACK custody (`receipt: none`), `CommandAccepted`, `ProviderOutcomeRecorded`, `ProjectionApplied` и `AllocationReceipt` независимы |
| `CT-13` | Клонированное или восстановленное подключение PostgreSQL и выведенная сессия egress ограждают устаревшие воркеры до вызова PSP (`provider.calls == 0`, `423` на неактивированном клоне) |
| `CT-14` | Повторные доставки через маппер учётных фактов дают несколько ACK доставки, одну квитанцию применения на стабильный `sourceFactRef` и ноль записей в GL |
| `CT-15` | Текущий (`N`) и закреплённый предыдущий (`N−1`) архивы контрактов сохраняют неизвестные поля ответа в digest RFC 8785, отклоняют подделанные расширения и отказывают в `currentOnlySchemas` на `N−1` |
| `CT-16` | Профиль внешнего исполнителя (`ledger-only`) выключает `execution` (`features.execution = false`, без скрытого воркера повторов) и принимает аутентифицированные наблюдения |
| `CT-17` | Сбой провижининга хоста после оплаты запускает повтор только провижининга (`chargeTriggered = false`) без лишних операций Billium и списаний PSP |
| `CT-18` | Разрыв границы retention outbox даёт `423 billium.recovery.required` (не `absent`) и чисто восстанавливается через `feed/bootstrap` + `feed/bootstrap/ack` |
| `CT-19` | `payment.cancel.v1` до отправки предотвращает вызов PSP (`known-terminal`), отмена после отправки отклоняется (`409`), поздний подписанный успех по отменённой авторизации удерживается как `held_discrepancy` (`late_positive_after_no_effect`) |
| `CT-20` | Переключение epoch `AuthorityRouter` направляет в `remote-billium` только новые намерения; unknown до переключения и возвраты после него остаются у исходного исполнителя |

## Границы свидетельств и проверка отчётов

Отчёты соответствуют `fixtures/integration/consumer/schema/report.json` (`protocol =
billium.consumer.contract.report.v1`, `evidence_class = consumer-contract`) и проверяются
`conformance/consumers/bridge/check-report.py`:

- `boundary = double` — `FaultInjectingPaymentDrivers` (`provider-double`) и `TransportFaultAdapter`
  (`transport-contract`), только для разработки. Не может дать `localRequiredSuiteComplete`, `externalReady` или
  `rolloutGatePassed`.
- `boundary = loopback` — реальные PHP 8.6 + PostgreSQL 19 + HTTP loopback-производитель + эталонный потребитель. Даёт
  `localRequiredSuiteComplete = true`, когда проходят все `CT-01…CT-20`, оставляя `externalReady = false` и
  `rolloutGatePassed = false`.
- `boundary = external-runtime` — прогон против независимого развёртывания потребителя (`--consumer-cmd`).
  - Без авторизованного внешнего окружения раннер выдаёт `status = "pending"`, `externalReady = false` и
    `rolloutGatePassed = false`: удалённый выкат заблокирован, локальные обязательные наборы остаются полными.
  - `paidPspTransactions` всегда `0`; платная транзакция PSP никогда не подразумевается.

### Команды

```bash
# Полный loopback-набор CT-01..20 на реальных PHP + PostgreSQL
docker compose run --rm toolchain bash scripts/test/consumer-contract.sh \
  --boundary loopback --suite all --report conformance/reports/consumer-loopback.json

# Проверка положительных и отрицательных фикстур отчётов и правил хешей и границ
docker compose run --rm toolchain python3 conformance/consumers/bridge/check-report.py \
  --fixture conformance/consumers/bridge/tests/reports
```
