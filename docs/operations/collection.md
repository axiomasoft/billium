# Взыскание просроченной задолженности

Если срок оплаты прошёл, сначала проверьте действующую политику и открытый остаток. Сохранённый шаг взыскания можно проследить от авторизации до квитанции ledger. При задержке платежа выясните, успел ли воркер зафиксировать разрешение на отправку. От этого зависит, можно ли доставить сохранённую команду или уже требуется поиск исхода.

## Найти дело и его шаги

Если известна ссылка обязательства, запросите `DunningQueries::findCaseByObligation($scope, $obligationRef, $collectionGeneration)` от имени этого продавца. Для найденного дела вызовите `listCaseSteps($scope, $caseRef)`. Так дежурный получает сохранённые шаги до любого решения о новом действии. Просмотреть уведомления и ручные вмешательства можно через `CollectionInterventionQueries`. [Чтение дел и шагов](../../packages/core/modules/collection/src/Contracts/DunningQueries.php) · [Журнал вмешательств](../../packages/core/modules/collection/src/Contracts/CollectionInterventionQueries.php)

## Проследить один шаг

Планирование и авторизацию отдельного шага предоставляет `DunningCaseService`. Ниже описаны также два внутренних обработчика фоновой работы, `DueCollectionWorker` и `CollectionRecoveryWorker`. В поставке у них нет команды Artisan. При диагностике выясните, как именно конкретный хост запускает эти обработчики и где хранит параметры очередного обхода. [Публичный сервис дел](../../packages/core/modules/collection/src/Contracts/DunningCaseService.php)

1. Проверьте параметры, с которыми хост вызвал `DueCollectionWorker::schedule`: область исполнения, версию мандата и поколения маршрутизации и взыскания. Используйте одинаковый `asOf` и следуйте `nextCursor` на всех страницах, включая пустые. Перед авторизацией модуль перепроверяет срок, политику и открытый остаток под блокировкой. Обязательство без `due_at` требует отдельной явной авторизации владельца.
2. Проверьте, что вместе с шагом сохранены цель погашения, команда исполнения и работа для `CollectionRecoveryWorker::run`. До отправки воркер повторяет сохранённую команду в пределах бюджета транспорта. Истёкший срок захвата работы тоже расходует попытку. При остановке обработки смотрите `billium_collection_work.last_reason`.
3. После фиксации разрешения на отправку воркер ищет исход у первоначального исполнителя по исходной попытке и аккаунту. Если у драйвера нет квалифицированного поиска, утрачена идентичность или истёк срок поиска, шаг остаётся для разбора. Истечение аренды работы не мешает execution принять позднее свидетельство. Когда результат применён в ledger, `reconcileParked` обновляет сохранённое дело без нового вызова провайдера.
4. При подтверждённом отсутствии эффекта сохраните квитанцию закрытия намерения. Для следующего шага после отказа провайдера хост классифицирует причину. После закрытия финансовой сессии восстанавливать можно шаги с уже зафиксированным разрешением на отправку. Неотправленная работа предыдущей эпохи остаётся приостановленной.

При авторизации `perPeriodCapMinor` ограничивает общую сумму за календарный месяц UTC по времени выдачи
авторизации. В лимит входят суммы по всем версиям согласия с теми же продавцом, окружением, `consentRef` и валютой
лимита. Суммы шагов в состояниях `cancelled` и `failed_terminal` исключаются. Успешный платёж учитывается до
начала следующего месяца UTC. [Расчёт лимита](../../packages/core/modules/collection/src/Internal/Services/CollectionAdmission.php) · [Проверка смены месяца](../../packages/core/tests/Collection/CollectionAdmissionTest.php)

## Уведомить клиента и восстановить доступ

| Событие | Действие хоста |
| --- | --- |
| Уведомление доставлено | Сохраните подтверждение по устойчивому `message_id`. Оно закрывает доставку сообщения. Состояние оплаты читайте по результату шага и квитанции ledger. Порт доставки — `CollectionNotificationPort`. |
| Наступил срок ограничения доступа | Обработайте `grace` или `read_only` из `billium_collection_host_signal` по политике самого приложения. Здесь же приходят `renewal_succeeded`, `renewal_failed` и `customer_action_required`. |
| Billium недоступен | Учитывайте свежесть `CollectionSignalService::readHostStatus`: `authoritative`, `stale` или `unknown`. У ответа `backupChargeAllowed = false`. После подтверждённой оплаты повторяйте только неудавшееся предоставление доступа. |

Не включайте PAN, CVV/CVC или секретные данные в адрес получателя и содержимое уведомления. Проверка отклоняет некоторые распознаваемые признаки, но не гарантирует обнаружение всех секретов.

Для ручной паузы, продолжения, переноса срока или отмены передайте право `collection.manual_override` (либо его вариант с продавцом), причину, текущую `expectedCaseRevision` и ссылки на доказательство `recoveryProofRef` и `recoveryProofDigest`. Принятое действие оставляет запись аудита и сигнал `manual_intervention`. Для уже отправленного шага с исходом `unknown` сначала восстановите результат платежа. [Поиск исходной попытки](execution.md#неизвестный-исход-попытки)

Ручное вмешательство не может установить успешную оплату или снять неизвестный исход. При деле `parked_unknown` или шаге `unknown` новое вмешательство отклоняется. Пауза и отмена также недоступны, пока есть авторизованный или отправленный шаг.

## Метрики и алерты

Владелец мониторинга хоста может выполнять этот запрос только на чтение к основной базе Billium для одного
маршрута collection. Параметры по порядку: инсталляция, продавец, окружение, пространство имён владельца намерения,
профиль исполнения и время сбора. Запрос возвращает одну строку с фиксированным набором метрик без значений меток.
Идентификаторы области, ссылки на аккаунты и операции, данные клиента и платежей в метки и тексты алертов не
попадают; детализация — в консоли оператора с контролем доступа.

<!-- collection-metrics -->
```sql
WITH target(installation_ref, seller_ref, environment, intent_owner_namespace, execution_profile, as_of) AS (
    VALUES (?::text, ?::text, ?::text, ?::text, ?::text, ?::timestamptz)
)
SELECT
    COALESCE(FLOOR(EXTRACT(EPOCH FROM MAX(t.as_of - w.next_attempt_at) FILTER (
        WHERE w.status IN ('due', 'leased') AND w.next_attempt_at <= t.as_of
    ))), 0)::bigint AS collection_oldest_due_age_seconds,
    COALESCE(FLOOR(EXTRACT(EPOCH FROM MAX(t.as_of - p.committed_at) FILTER (
        WHERE (s.status = 'unknown' OR e.state = 'unknown') AND p.committed_at <= t.as_of
    ))), 0)::bigint AS collection_oldest_unknown_age_seconds,
    COUNT(*) FILTER (WHERE s.status = 'failed_terminal' AND s.decline_category IS NOT NULL)
        AS collection_classified_declines,
    COALESCE(SUM(GREATEST(w.delivery_claims - 1, 0)), 0)::bigint
        AS collection_transport_retries
FROM target t
JOIN public.billium_collection_authorization a USING (
    installation_ref, seller_ref, environment, intent_owner_namespace, execution_profile
)
JOIN public.billium_collection_work w USING (step_id, seller_ref, environment)
JOIN public.billium_collection_step s ON s.id = a.step_id
LEFT JOIN public.billium_collection_dispatch_permit p ON p.step_id = a.step_id
LEFT JOIN public.billium_execution_attempt e
    ON e.installation_ref = a.installation_ref AND e.seller_ref = a.seller_ref
    AND e.environment = a.environment AND e.attempt_ref = p.attempt_ref;
```

- **Возраст очереди** — сколько просрочена работа от срока или истёкшего lease.
- **Возраст `unknown`** — время с исходного разрешения на отправку для нерешённых шагов и попыток, включая
  запаркованные.
- Ноль означает, что в категории нет просроченного.
- Метрики отказов и повторов транспорта считают сохранённые шаги и строки работы. Повтор транспорта — это claim до
  отправки после первого claim того же шага; успешные поиски и новые шаги политики его не увеличивают.

Пороги, частоту сбора и окна задаёт хост. Неудачный или устаревший сбор — это отсутствие данных.

| Алерт | Условие | Действие |
|:--|:--|:--|
| Очередь просрочена | `collection_oldest_due_age_seconds` выше порога | Проверьте здоровье воркеров, текущую допущенную сессию и работу маршрута; проверьте сохранённую команду и разрешение на отправку. |
| Исход не решён | `collection_oldest_unknown_age_seconds` выше порога | Разрешите исходную попытку квалифицированным поиском и сверьте с ledger. При закрытом окне или смене полномочий — [восстановление execution](execution.md#неизвестный-исход-попытки). |
| Растут отказы | `collection_classified_declines` растёт сверх порога | Проверьте применённые свидетельства и классификацию в замороженной политике dunning, остаток долга — до следующего шага. |
| Растут повторы доставки | `collection_transport_retries` растёт сверх порога | Проверьте истёкшие lease, доступность guard-а и бюджет транспорта; до вмешательства — исходную квитанцию или доказательство отсутствия эффекта. |

При недоступности фискального сервиса сохраните квитанцию аллокации и найдите исходное фискальное намерение
(см. [путь фискального чека](../developer/flows.md#фискальный-чек)).

Для `requires_action` направьте сигнал действия клиента обработчику хоста; обязательство остаётся открытым до
подтверждённой оплаты.

## Проверка взыскания на стенде

Сквозной тест на одноразовой тестовой базе PostgreSQL:

```bash
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/tests/Collection/CollectionIntegrationTest.php
```

Он использует `DeterministicPaymentDriver`, `SimulatedFiscalDriver`, подписанную имитацию доставки исходов и реальный
снимок PostgreSQL. Квалификация реального провайдера и активация проверяются отдельно.
