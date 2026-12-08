# Подготовка PostgreSQL и проверка профиля

Выделите отдельные подключения для миграций и рабочего процесса. До допуска трафика проверьте роли, примените схему и зарегистрируйте события включённых модулей. Если развёртывание будет отправлять платежи, проверьте также профиль для выбранного окружения. [Регистрация событий](outbox-feed.md#регистрация-контрактов-событий)

## Подключение к PostgreSQL

Нужен PostgreSQL 19 или новее.

```php
'pgsql' => [
    'driver' => 'pgsql',
    // host, port, database, username, password...
    'search_path' => 'public',
    'options' => [
        PDO::ATTR_EMULATE_PREPARES => false,
        Pdo\Pgsql::ATTR_DISABLE_PREPARES => true,
    ],
],
```

| Опция | Значение | Зачем |
|:--- |:--- |:--- |
| `PDO::ATTR_EMULATE_PREPARES` | `false` | Параметры передаются серверу как типизированные значения; PDO не подставляет их в текст SQL. |
| `Pdo\Pgsql::ATTR_DISABLE_PREPARES` | `true` (рекомендуется) | Каждый запрос уходит вместе с параметрами за один round trip (`PQexecParams`), без отдельного именованного prepare. Laravel всё равно готовит запрос заново, поэтому именованный statement не переиспользуется. Безымянным statement-ам не нужен учёт prepared statements в PgBouncer. |

Тесты Billium работают ровно с этими опциями (`packages/core/tests/TestEnvironment.php`).

## Режимы подключения

| Режим | Назначение | Требования |
|:--- |:--- |:--- |
| Прямое подключение к PostgreSQL 19+ (порт `5432`) | Обязательно для `packman:schema:migrate` и любого DDL | Опции выше. Базовые миграции создают таблицы с нуля; индекс на живой таблице строится через `OnlineDdl` с собственным `lock_timeout`. |
| PgBouncer ≥ 1.21, `pool_mode = transaction` (порт `6432`) | Поддерживается для рабочего трафика | С `ATTR_DISABLE_PREPARES => true` настройка `max_prepared_statements` не нужна; с нативными prepare — `max_prepared_statements >= 200`. **Миграции через пулер не запускать.** |
| PgBouncer < 1.21 | Только с `ATTR_DISABLE_PREPARES => true` | Старый PgBouncer не умеет отслеживать именованные prepared statements между серверными соединениями. |

## Роли базы данных

Billium разделяет две роли:

- **владелец схемы** (`DB_OWNER_USERNAME` в тестовом окружении) — выполняет миграции и
  `billium:event-contracts:register`;
- **рабочая роль** (`DB_USERNAME`) — без владения схемой, без `CREATE`, без унаследованных прав владельца и без
  прямого DML по защищённым таблицам. Денежные таблицы ledger она меняет только через защищённые функции
  (`SECURITY DEFINER`).

Права рабочей роли выдают миграции (`RuntimeGrants`, `LedgerPrivileges`). При установке ledger проверяет, что роли различаются, рабочая роль не владеет схемой и не унаследовала права владельца. Миграция останавливается при избыточных полномочиях. Doctor сообщает об отключённой настройке `billium.runtime_role.preflight` в production. [Проверки и выдача прав](../../packages/core/modules/ledger/src/Internal/Repositories/LedgerPrivileges.php)

Если владелец схемы не может устанавливать расширения в базе, заранее установите `btree_gist` от имени администратора PostgreSQL. Расширение требуется для миграций расписания.

## Таймауты

Billium сам выставляет лимиты на уровне транзакции, сессионные значения хосту не нужны:

| Настройка | Где | Значение |
|:--- |:--- |:--- |
| `statement_timeout`, `idle_in_transaction_session_timeout` | каждая корневая операция (`DatabaseOperationRunner`) | `billium.runner.root_deadline_ms`, по умолчанию 30 с |
| `lock_timeout` | захват ключа идемпотентности (`DatabaseIdempotencyStore`) | `billium.idempotency.lock_timeout_ms`, по умолчанию 5 с; после захвата транзакции возвращается прежнее значение |
| `lock_timeout` | закрытие финансовой сессии (`DatabaseInstallation`) | `billium.financial_session.seal_lock_timeout_ms`, по умолчанию 5 с; после блокировки сессии возвращается прежнее значение |
| `lock_timeout`, `statement_timeout` | миграции существующих таблиц | `SET LOCAL` в каждой миграции |

Корневая операция, упавшая из-за конфликта сериализации (`40001`), взаимной блокировки (`40P01`) или изменившегося
плана блокировок, откатывается и повторяется целиком — до `billium.runner.max_attempts` попыток (по умолчанию 3).
Перед повтором после `40001` и `40P01` исполнитель делает паузу 5–25 мс, умноженную на номер попытки, чтобы столкнувшиеся
транзакции не начали заново одновременно; пауза идёт после отката и не держит блокировок.

## Гарантии рабочего режима

1. **Нет сессионных advisory-блокировок.** Команды feed сериализуются через таблицу
   `billium_feed_command_lease` (монотонный `lease_epoch`, токен `lease_token`), поэтому всё работает за PgBouncer в
   режиме transaction pooling.
2. **Онлайн-DDL.** Новые миграции существующих таблиц обязаны ставить `SET LOCAL lock_timeout`, добавлять ограничения в два шага
   (`ADD CONSTRAINT... NOT VALID`, затем `VALIDATE CONSTRAINT` отдельной миграцией) и создавать индексы на больших
   таблицах через `OnlineDdl::createIndexConcurrently()` вне транзакции. Подробнее —
   [миграции](../developer/migrations.md).
3. **Изоляция через RLS.** Базовые миграции новой установки создают политики для рабочей роли. Корневые операции и поддерживаемые читатели выставляют транзакционный контекст `billium.installation_ref`, `billium.seller_ref` и `billium.environment`. Воркер общей очереди outbox использует отдельное владельческое подключение. Не передавайте учётные данные воркера в процессы, обслуживающие клиентские запросы.

### Обновление существующей базы с квитанциями

1. Из каталога нового релиза запустите две подготовительные миграции от владельца схемы, пока прежние процессы обслуживают запросы. Команда использует ту же таблицу миграций, что и Packman. Запускайте одну задачу миграции на базу.

   ```bash
   billium_core="$(php -r 'require "vendor/autoload.php"; echo Composer\InstalledVersions::getInstallPath("axiomasoft/billium-core");')"
   php artisan migrate --database=billium_owner --realpath --force \
     --path="$billium_core/database/migrations/platform/2026_12_02_100005_create_billium_opaque_receipt_lookup.php" \
     --path="$billium_core/database/migrations/platform/2026_12_02_100006_backfill_billium_opaque_receipt_lookup.php"
   ```

   Установка триггера кратковременно блокирует запись квитанций и прекращает ожидание блокировки через 2 секунды. После коммита триггер учитывает новые квитанции, а миграция переносит историю порциями до 1000 строк, каждая в своей транзакции. При сбое можно повторить подготовку. Проверка длительности на копии базы нужна для планирования нагрузки, а остановка записи на время переноса истории не требуется. Запуск подготовки с `--modules` создаёт внешнюю транзакцию Packman и запрещён для базы с квитанциями.
2. Для переключения остановите старые рабочие процессы и дождитесь завершения активных операций. Примените финальную миграцию platform без `--modules`, затем миграции модулей и запустите новый релиз. Финальная миграция переводит platform на схему 7 и заменяет право старой роли на прямую запись в журнал безопасным вызовом.

   ```bash
   php artisan packman:schema:migrate --scope=central --database=billium_owner --force
   php artisan packman:schema:migrate --scope=central --database=billium_owner --modules --force
   ```
3. Если миграции документов установлены, после их коммита проверьте ограничения отдельным сеансом `psql` с базой и ролью из подключения `billium_owner`. Укажите фактическое имя схемы. Сканирование не удерживает блокировки расширения схемы. При сбое команду можно повторить.

   ```bash
   psql -X -v billium_schema=public -f "$billium_core/database/maintenance/validate-closing-documents.sql"
   ```

Для восстановления включайте таблицу квитанций и её справочник в один снимок.

Выбирайте `billium.schema` до первой установки. Для существующей базы сохраняйте прежнюю схему. Уже зарегистрированные базовые миграции при обновлении повторно не выполняются, поэтому новая конфигурация не переносит существующие таблицы и не устанавливает на них политики RLS. Проверьте фактические политики развернутой базы перед изменением модели доступа.

## Манифест профиля развёртывания

Перед активацией каждое развёртывание описывается JSON-манифестом по схеме `specs/deployment-profile.schema.json`.
Валидатор — `scripts/quality/deployment-profile.py`.

Типы манифестов:

- **`contracts-only`** (`profileType: "contracts-only"`, `activationMode: "contracts-only"`,
  `modules.executionEnabled: false`, `qualification.status: "not_applicable"`) — не требует продавца, платёжного
  драйвера, политики хранения, SLO и квалификации провайдера. Не может пройти проверку `--require-live`.
- **рабочие профили** (`embedded`, `standalone`, `remote`) — требуют разделы `seller`, `authority`,
  `mandateAndFiscal`, `retention`, `slo`, `evidenceRefs`, а при включённом исполнении ещё и `driver`.
- **живая активация** (`activationMode: "live"` или `environment: "production"` при
  `modules.executionEnabled: true`) — включает строгие правила ниже.

Манифест **не допускается** к живой активации, пока не выполнено всё следующее:

1. Квалификация подтверждена провайдером: `qualification.status == "qualified"` и
   `qualification.mode == "provider_verified"`. Свидетельства тестовых двойников (`mode == "simulated"`) никогда не
   разрешают живое исполнение.
2. Нет открытых пробелов: `qualification.unresolvedGaps` пуст, заполнены `manifestRef`, `checkedAt`,
   `officialSources` и `liveEvidenceRefs`.
3. Поддержан исторический поиск и возврат: `driver.historicalLookupSupported` и
   `driver.historicalRefundSupported` равны `true`, а `driver.capabilities` содержит поиск (`lookup_by_provider_id`
   или `lookup_by_reference`), `webhook_authenticity` и `webhook_event_identity`.
4. Определены полномочия и остановка исходящих вызовов: задан `authority.owner`,
   `authority.writerAuthorityKind != "none"`, `authority.egressQuiesceSupported == true`, непустой
   `authority.egressQuiesceRunbookRef`, `authority.fencingEpochRequired == true`.
5. Мандаты и фискализация описаны полностью: `recurringMandateEnabled` требует `mandatePolicyRef` и возможности
   драйвера `recurring_consent`; любой `fiscalMode`, кроме `none`, требует `fiscalProfileRef`.
6. Хранение и SLO: `retention.legalHoldSupported == true`, положительные сроки хранения и явные SLO
   (`availabilityTargetPct`, `p95LatencyMs`, `rpoSeconds`, `rtoSeconds`, `escalationContact`).
7. Есть все шесть ссылок `evidenceRefs` (`releaseEvidenceRef`, `retentionPolicyRef`, `restoreDrillRef`,
   `securityGateRef`, `supplyChainRef`, `qualificationEvidenceRef`), и в манифесте нет встроенных секретов.

## Как проверить свой манифест

Для интеграции только кодеков используйте [пример профиля контрактов](../../fixtures/qualification/deployment/contracts-only.json). [Пример удалённого исполнения](../../fixtures/qualification/deployment/remote-live.json) содержит синтетические сведения о владельце и квалификации. По нему можно проверить форму манифеста. Для реального запуска заполните поля свидетельствами выбранного провайдера и рабочего окружения. JSON Schema проверяет форму и сочетания полей. Команда ниже также ищет встроенные секреты в значениях манифеста, а с флагом `--require-live` требует допуска к реальному исполнению.

```bash
python3 scripts/quality/deployment-profile.py fixtures/qualification/deployment/contracts-only.json --json
python3 scripts/quality/deployment-profile.py fixtures/qualification/deployment/remote-live.json --require-live --json
```

Подставьте путь к манифесту своей установки в соответствующую команду. Код 0 означает, что переданные данные прошли проверки валидатора. Проверку досье при старте и допуск каждой новой исходящей операции выполняет хост. [Допуск к исполнению](execution.md#включение)
