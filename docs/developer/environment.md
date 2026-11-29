# Среда разработки

Вся проверка воспроизводимо идёт в Docker-образе `toolchain`: PHP 8.6.0, Composer 2.11.3, Dart SDK 3.14.1, Python 3.15.2 и закреплённые
инструменты Python (`docker/toolchain/requirements.txt`). `compose.yaml` запускает его с `UID:GID` пользователя
хоста, поэтому созданные в контейнере файлы остаются вашими. В Compose также есть PostgreSQL 19.0 с раздельными ролями
владельца (фикстуры и миграции) и непривилегированной рабочей ролью; пароли — одноразовые тестовые значения.

## Первый запуск

Корневой Composer использует локальный пакет инструментов версии `v0.1.1`. Перед сборкой поместите его в каталог из записи `repositories` с типом `path`. Compose монтирует этот каталог в toolchain. [Конфигурация Composer](../../composer.json) · [Монтирования Compose](../../compose.yaml).

```bash
mkdir -p .ci-cache/composer .ci-cache/pub
docker compose build toolchain
docker compose run --rm toolchain composer install --no-interaction
docker compose up -d postgres
docker compose run --rm toolchain php scripts/db/preflight.php
docker compose run --rm toolchain bash scripts/ci.sh                  # полный gate
docker compose run --rm toolchain bash scripts/ci.sh --layer lint
docker compose run --rm toolchain bash scripts/ci.sh --list           # слои и их содержимое
docker compose run --rm toolchain bash scripts/smoke/consumer-install.sh php
```

## Как устроен локальный gate

`scripts/ci.sh` — единственное место, где описан состав проверок. `--step <name>` запускает часть слоя
(`--list-steps` печатает шаги). Полный локальный прогон выполняет `lint`, `derived` и `dart` параллельно, затем `php`,
затем `conformance`. Первые три не берут lease тестовой базы; `php` и `conformance` делят кластер и идут по порядку.
Внутри `php` сначала идут тесты Pest без группы `pg`, затем параллельные `pg` (своя база на воркер), затем
`pg-serial` в одиночку. Слой без предмета проверки или с отсутствующим инструментом — красный, а не пропущенный.

Производные файлы перегенерируются скриптом, который назван в ошибке `--check` (например,
`python3 scripts/spec/identities.py`). Слой `php` запускает Packman как
`php -d memory_limit=1G vendor/bin/packman gate`, с тем же лимитом памяти — `php-api --check`,
`error-codes --check` и `config-schema --check`.

В CI те же шаги идут графом параллельных задач — см. [CI](ci.md).

## Тестовая база данных

`scripts/db/preflight.php` падает, если нет pdo_pgsql, версия PostgreSQL ниже 19, у рабочей роли небезопасные права, нет
учётных данных владельца или рабочей роли, или имя базы не оканчивается на `_test`.

`scripts/db/prepare-worker-template.php` мигрирует шаблонную базу `billium_worker_schema_test`. Воркер параллельного
прогона получает базу `billium_${TEST_TOKEN}_test`. Обычные тесты очищают таблицы
`TRUNCATE... RESTART IDENTITY CASCADE` и используют реальные транзакции рабочей роли; `RefreshDatabase` и
`DatabaseTransactions` запрещены. Lease тестового набора сериализует независимые прогоны против одной базы.

Переменные окружения для локального PostgreSQL вне Docker — те же, что в `compose.yaml`. Для тестов PostgreSQL задайте `DB_CONNECTION=pgsql`, `DB_HOST`, `DB_PORT`,
`DB_DATABASE`, `DB_USERNAME` (рабочая роль), `DB_PASSWORD`, `DB_OWNER_USERNAME`, `DB_OWNER_PASSWORD` и `PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1`. Перед запуском конкурентного теста экспортируйте эти значения в окружение дочерних PHP-процессов.

## Проверки по задаче

| Вы изменили | Команда в контейнере toolchain |
| --- | --- |
| API сервера | `python3 scripts/spec/check-server-api.py --check`, затем `bash scripts/ci.sh --step conformance-server` |
| Схему, набор модулей или генерируемые файлы | `bash scripts/ci.sh --layer derived` |
| Формат импорта или передачу полномочий | `bash scripts/ci.sh --layer lint`, затем `bash scripts/ci.sh --step conformance-integration` |
| Денежную команду | Сначала запустите тест команды на PostgreSQL, затем `bash scripts/ci.sh --step php-pg` и `bash scripts/ci.sh --step php-pg-serial` |

Отчёты интеграционных проверок описывают результат на фикстурах и локальных адаптерах. За свидетельствами реальной интеграции обращайтесь к [критериям готовности](../operations/integration-readiness.md). Команды Artisan для установленного приложения приведены в [общем руководстве](../guide/README.md).
