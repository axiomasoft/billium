# Остановка и вывод модуля из эксплуатации

Перед отключением модуля запросите preview перехода и проверьте принятые операции, неизвестные исходы, неэкспортированные факты и доступность исторического чтения. В режиме `draining` можно завершить уже принятую работу. Переход к `retired` требует устранить оставшиеся препятствия.

Контракты — `Billium\Core\Contracts\Modules\*` (`ModuleAdmissionGate`, `ModuleTransitionPlanner`,
`ModuleStateReader`), правила — `ModuleLifecycle`. Состояние хранится в `billium_module_state`, журнал переходов —
в `billium_module_transitions` (только добавление). Переход выполняет `Installation::transitionModule()` с
`ModuleTransitionRequest`: platform берёт общий барьер сессии и блокирует строки затронутых модулей для изменения. Под этими блокировками он заново проверяет зависимости и факты владельца, а для `recovery_only` и `retired` требует `ModuleTransitionEvidence` — одной ссылки на свидетельство
недостаточно. Денежные обработчики проверяют допуск модуля (`ModuleAdmissionGate`) в той же корневой транзакции,
после захвата ключа идемпотентности и блокировки инсталляции.

## Состояния и классы операций

`accepting → draining → recovery_only → retired`. Допустим возврат `draining → accepting` (resume); пропуск шагов и
выход из `retired` — нет. Решение о допуске операции принимается по её классу, а не одним флагом.

| Класс операции | accepting | draining | recovery_only | retired |
|---|---|---|---|---|
| `new_intent` — новый intent/occurrence/usage/charge | да | нет | нет | нет |
| `frozen_intent_completion` — шаг уже принятого intent со старым frozen binding | да | да | нет | нет |
| `original_owner_refund` — новая refund-команда по старому charge | да | да* | нет | нет |
| `receipt_replay` | да | да | да | да |
| `historical_read` | да | да | да | да |
| `unknown_resolution` — lookup/reconciliation | да | да | да | нет |
| `callback_custody` — inbox custody, проверка callback | да | да | да | нет |
| `observed_fact_recording` — запись подтверждённого внешнего факта | да | да | да | нет |

\* Возврат проводит исходный исполнитель с проверкой блокировки, доступной суммы и текущих прав. `ModuleAdmission.conditions` возвращает эти
проверки вызывающему. Возврат — отдельная возможность, её нельзя потерять из-за остановки новых списаний.
В `recovery_only` новая команда возврата закрыта как новое денежное намерение; пока по модулю есть обязательства
возврата, он не может стать `retired`.

У конкретного модуля доступные классы перечислены в `disablePolicy.keeps`. Например, для `usage` сохраняются повтор и чтение. В `recovery_only` можно зафиксировать подтверждённый факт провайдера. Неизвестный исход блокирует окончательный вывод модуля и требует сверки.

## Что проверить у конкретного модуля

| Модуль | Что остаётся при остановке новой работы |
| --- | --- |
| `collection` | Восстановление уже отправленных платежей в execution. Новые шаги взыскания и их планирование прекращаются. |
| `execution` | Исходный исполнитель обслуживает исторический поиск, приём сведений, сверку и разрешённые возвраты. При остановке учитывайте зависимые модули из `cascade`. |
| `usage` | Принятые данные доступны читателям. Попытку от нового источника модуль отклоняет до приёма данных. |
| `documents` | Исторические номера и зафиксированные документы доступны для чтения. Выставленный счёт сохраняет состояние при остановке рендера или доставки. |
| `ledger` | Пока хост принимает наблюдения платежей или история осталась без читателя, остановку блокируют проверки перехода. |

## Preview (`ModuleTransitionPlanner`)

`previewTransition` и `previewUninstall` только читают и возвращают `ModuleTransitionPreview`: `allowed`, `blockers[]`
(код, число, детали), `cascade[]`, `stillServed[]`, `purgesData = false`. Факты (`ModuleTransitionFacts`) заполняет
владелец хранения.

| Переход | Блокеры |
|---|---|
| любой | `transition_invalid` (пропуск шага, выход из retired), `module_unknown` |
| → draining / recovery_only | зависимые модули (`dependent_module_active`, либо `cascade` у execution), `historical_reader_missing`, `host_observations_active` (ledger) |
| → recovery_only | дополнительно `pending_operations` (принятая работа завершается в draining) |
| → retired | всё из `retirementPolicy.blockers`: `pending_operations`, `unknown_effects`, `feed_gaps`, `unexported_facts`, `outbox_inbox_gaps`, `historical_reader_missing`, `dependent_module_active`; по модулю также `active_bindings`, `secret_recovery_dependency`, `retention_floor` |

## Удаление пакета с сохранением истории

Удаление пакета — отдельная операция, она не удаляет ни схему, ни данные. `previewUninstall`:

- при наличии истории модуль должен быть `retired` (`module_not_retired`) и иметь установленный совместимый
  read/recovery bundle (`read_bundle_missing`), иначе удаление запрещено;
- block-list строится до удаления: исторические DTO/schema/binding/driver readers, pending intents, legal documents,
  неэкспортированные факты, retention floors;
- модуль без истории (никогда не использовался) удаляется без bundle.

Purge — привилегированная retention operation владельца retention: legal hold, backup/restore proof, floors/tombstones,
audit receipt. Автоматического purge денежной схемы нет (`uninstallPolicy.schemaPurge = never_automatic`), а
destructive `down()` для финансовых миграций не пишется. Отзыв секретов — отдельное действие с явным влиянием на
recovery (`secret_recovery_dependency`); revocation не «закрывает» unknown.

## Как определить, выключен ли модуль

Проверяйте состав в конфигурации, состояние модуля в этой установке и класс запрошенной операции. Наличие SQL-таблицы показывает только то, что её миграция уже выполнялась. Например, плагин platform регистрирует наборы миграций для platform, ledger, usage, rating, schedule, documents и collection. При установке этих наборов в базе могут появиться таблицы для ещё выключенной функции. Набор execution регистрирует отдельный плагин. [Наборы platform](../../packages/core/src/Database/BilliumSchemaSetProvider.php) · [Набор execution](../../packages/core/src/Database/ExecutionSchemaSetProvider.php)

Для уже работавшего модуля сохраняйте установленные таблицы, читателей и доступ к привязкам на всё время завершения операций. Порядок создания или обновления схемы описан в [руководстве по миграциям](../developer/migrations.md).

## Процедура

1. Получите preview перехода в `draining`. Если результат содержит `cascade`, обсудите остановку с владельцами перечисленных модулей. Запись применит допустимый каскад в той же транзакции. При переходе в `recovery_only` и `retired` каждый владелец каскада должен подтвердить завершение своей работы.
2. `transitionModule(... target: draining...)`. Дождитесь завершения принятой работы, затем переход в
   `recovery_only`; неизвестные исходы остаются под поиском и ручным разбором.
3. `retired` — только при пустом списке блокеров; затем `previewUninstall` и сохранение read bundle перед удалением
   пакета.
4. Зафиксируйте исход под исходным идентификатором перехода. После ошибки `blocked` проверьте причины и новые факты владельцев. Очистку данных согласуйте отдельно с владельцем политики хранения. [Реализация перехода](../../packages/core/modules/platform/src/Internal/Installation/DatabaseInstallation.php)
