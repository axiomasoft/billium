# Настройки приложения

Значения по умолчанию задают пакеты. Приложение переопределяет их в `config/billium.php` и `config/billium-server.php`. При загрузке валидатор проверяет имена и типы параметров. При опечатке сообщение указывает путь к неверному ключу. [Настройки ядра](../../packages/core/config/billium.php) · [Схема конфигурации](../../packages/core/resources/schemas/config.schema.json)

## Композиция и модули

Для встроенного учёта достаточно композиции по умолчанию. Ниже показана конфигурация отдельного HTTP-сервиса учёта. В этом примере платёж принимает внешняя система, а Billium учитывает долг, собирает данные о потреблении и применяет тариф. Для `ledger-only` установите `axiomasoft/billium-server` и подключите [адаптеры HTTP](server.md).

```php
<?php

return [
    'connection' => 'billium_runtime',
    'installation_ref' => env('BILLIUM_INSTALLATION_REF'),
    'modules' => [
        'composition' => 'ledger-only',
        'enabled' => ['platform', 'ledger', 'usage', 'rating'],
    ],
    'usage' => ['enabled' => true],
    'rating' => ['enabled' => true],
];
```

В любой поддерживаемой композиции нужны platform и ledger. Для schedule дополнительно нужен rating, для documents — ledger, для collection — ledger и execution. HTTP-пакет обязателен в `ledger-only` и `remote-billium`, допустим во встроенной композиции по умолчанию и исключён в `standalone-billium`. Исполнение через провайдера обязательно для `remote-billium`, доступно для `standalone-billium` и исключено в обеих композициях с внешним исполнителем. [Назначение композиций](overview.md) · [Состав и зависимости модулей](../developer/modules.md)

## Установка и выбор модулей

| Ключ | По умолчанию | Смысл |
| --- | --- | --- |
| `connection` | `null` | имя рабочего подключения из `database.connections` или `null` для подключения по умолчанию |
| `installation_ref` | `env('BILLIUM_INSTALLATION_REF')` | идентификатор установки (пустая строка равнозначна `null`) |
| `usage.enabled`, `rating.enabled`, `schedule.enabled`, `documents.enabled`, `collection.enabled` | `false` | второй флаг включения необязательных модулей |
| `modules.composition` | встроенный учёт с внешним исполнителем | профиль установки. Для выбора стандартного профиля опустите ключ |
| `modules.enabled` | `['platform', 'ledger']` | список модулей |

## Допуск и время выполнения

| Ключ | По умолчанию | Смысл |
| --- | --- | --- |
| `runner.max_attempts` | `3` | максимальное число попыток корневой операции, включая первую (≥ 1) |
| `runner.root_deadline_ms` | `30000` | лимит в миллисекундах для `statement_timeout` и `idle_in_transaction_session_timeout` корневой транзакции |
| `financial_session.seal_lock_timeout_ms` | `5000` | `lock_timeout` при запечатывании финансовой сессии |
| `idempotency.lock_timeout_ms` | `5000` | `lock_timeout` при захвате ключа идемпотентности |
| `runtime_role.preflight` | `true` | при значении `false` в production doctor сообщает `billium.runtime_role.preflight_disabled`. Права рабочей роли настраивает владелец PostgreSQL |
| `ledger.refund_reconcile_after_seconds` | `3600` | окно согласованности, после которого `billium:ledger:reconcile-refunds` сравнивает базу возвратов |

## Публикация, чтение и приём событий

| Ключ | По умолчанию | Смысл |
| --- | --- | --- |
| `outbox.relay_batch` | `100` | сколько доставок relay забирает за раз, если не задан `--limit` |
| `outbox.claim_seconds` | `60` | время, на которое воркер забирает доставку. Истечение этого срока расходует попытку |
| `outbox.retention_floor_seconds` | `null` | минимальный возраст доставленных событий для очистки. Без него `billium:outbox:prune` отказывается работать (≥ 0) |
| `outbox.delivery_backoff_seconds` | `5` | база экспоненциальной задержки после неудачной доставки |
| `outbox.delivery_budget` | `10` | число неудач до парковки сообщения |
| `outbox.maintenance_connection` | `null` | подключение воркера для доставки и очистки outbox. При активном RLS для общей очереди требуется владельческое подключение |
| `feed.bootstrap_lease_seconds` | `60` | срок аренды bootstrap-снимка feed |
| `feed.signing_key` | `null` | ключ подписи токенов feed (строка, `base64:` или `SecretRef`). По умолчанию используется `app.key`. Задавайте независимо от копий базы |
| `inbox.retry_backoff_seconds` | `5` | задержка повтора приёма входящего сообщения (≥ 0) |
| `inbox.retry_budget` | `10` | число повторов до парковки входящего сообщения |

## Исходящие платежи

| Ключ | По умолчанию | Смысл |
| --- | --- | --- |
| `execution.outgoing_enabled` | `false` | разрешение исходящих платёжных эффектов |
| `execution.release_evidence_ref` | `null` | ссылка на досье квалификации релиза, проверенное хостом |
| `execution.retention_policy_ref` | `null` | ссылка на политику хранения и приостановки удаления данных |

При включении `execution.outgoing_enabled` хост обязан предоставить обе ссылки и адаптер `ExecutionReadiness`, который проверит доказательства до допуска исходящей работы. [Проверка готовности исполнителя](../operations/execution.md)

## Ключи сервера

| Ключ | По умолчанию | Смысл |
| --- | --- | --- |
| `billium-server.max_body_bytes` | `1048576` | максимальный размер тела запроса, байт (1…16777216) |
| `billium-server.max_depth` | `64` | максимальная глубина вложенности JSON (1…511) |
