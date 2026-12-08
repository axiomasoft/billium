# Тестирование

Тесты пишутся на Pest 5 (PHPUnit 13) и Dart `test`; общие векторы контрактов лежат в `fixtures/` и прогоняются через
адаптеры обоих языков. Среда — [environment.md](environment.md).

## Наборы и группы

| Набор | Где | Как запустить |
| --- | --- | --- |
| Тесты без PostgreSQL | unit, контракты, проверки загрузки хоста, в том числе на SQLite | `bash scripts/ci.sh --step php-unit` |
| PostgreSQL | группа `pg`, без `pg-serial` | `bash scripts/ci.sh --step php-pg` |
| PostgreSQL последовательно | группа `pg-serial` | `bash scripts/ci.sh --step php-pg-serial` |
| Сервер | группа `server` и `packages/server/tests` | `vendor/bin/pest packages/server/tests` |
| Dart | `packages/contracts-dart/test` | `cd packages/contracts-dart && dart test` |
| Python-инструменты | `scripts/*/tests`, `conformance/**/tests` | `python3 -m unittest discover -s scripts/spec/tests -p 'test_*.py'` |
| Conformance | `conformance/` | `bash scripts/ci.sh --layer conformance` |

Группы `pg`, `pg-serial` и `server` выбирают задачи CI; других групп в тестах нет. `pg-serial` выполняется одним
процессом: эти тесты читают горизонт транзакций кластера (xmin), и чужая транзакция сломала бы счётчики горизонта
feed и очистки.

Шаги `php-pg` и `php-pg-serial` выполняют preflight и готовят шаблон базы до запуска Pest. В Compose переменные уже заданы для отдельной тестовой PostgreSQL. При запуске с хоста экспортируйте `DB_CONNECTION=pgsql` и параметры подключения к выделенной тестовой базе до старта Pest. Параллельные проверки и проверки конкурентности запускают дочерние PHP-процессы, которые также должны получить это окружение. Значение по умолчанию в `phpunit.xml` — SQLite. [Подготовка тестовой базы](environment.md#тестовая-база-данных) · [Параметры тестового окружения](../../phpunit.xml)

Из корня репозитория в toolchain можно запустить тесты одного модуля:

```bash
vendor/bin/pest packages/core/modules/ledger/tests --exclude-group=pg
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 vendor/bin/pest packages/core/modules/ledger/tests --group=pg
```

`composer test` охватывает все пакеты за исключением группы `pg`. Для полной проверки PostgreSQL команда `composer test:pg` сначала запускает параллельную группу, затем последовательную.

## Где какие тесты

| Каталог | Что проверяет |
| --- | --- |
| `packages/*/tests/Unit`, `packages/core/modules/*/tests/Unit` | Чистая логика: деньги, кодеки, политики, стратегии тарификации. |
| `…/tests/Feature`, `…/tests/Commands`, `…/tests/Queries` | Публичные API модулей на реальной базе. |
| `…/tests/Concurrency` | Гонки нескольких процессов PHP против PostgreSQL (барьеры, блокировки, повторы). |
| `…/tests/Schema`, `packages/core/tests/Schema` | Схема после миграций: таблицы, ограничения, права рабочей роли. |
| `…/tests/Drill`, `packages/core/tests/Drill` | Учения: восстановление, клон, обновление со смешанными версиями. |
| `packages/core/tests/Arch`, `packages/*/tests/Arch` | Архитектурные правила (см. ниже). |
| [Проверки конфигураций и восстановления](../../packages/core/tests/Qualification) | Проверка состава пакетов, сохранения данных после сбоя, изоляции и планов запросов. |
| `tests/minimal-host` | Минимальные хост-приложения для smoke-установки. |

## Архитектурные тесты

- `ModuleBoundariesTest` — модуль не импортирует `Internal` другого модуля (только публичные `Contracts`, `Data`,
  `Enums` и т. п.); модули не используют Eloquent, публичные каталоги — фасад `DB`; тесты не используют `RefreshDatabase` и
  `DatabaseTransactions`.
- [ModuleDependencyDirectionTest](../../packages/core/tests/Arch/ModuleDependencyDirectionTest.php) сверяет импорты с объявленными пакетами и проверяет граф на циклы. В rating прикладные вызовы соседних модулей сосредоточены в адаптерах. Регистраторы и карта возможностей связывают эти адаптеры с контрактами.
- `TableOwnershipTest` — каждая таблица принадлежит ровно одному модулю и объявлена в его `ownedTables`.
- `ImportBoundaryTest` — поверхности импорта не содержат имён внешних продуктов и прямых подключений к чужим базам.
- `packages/contracts/tests/Arch` — публичные типы помечены `#[Api]`/`#[Spi]`, снимки идентичностей актуальны.
- `NoFloatTypeRule` (PHPStan) и `scripts/lint/no-double.py` (Dart) не пускают `float`/`double` в денежные пути.

## Принципы

- **Реальная база.** Всё, что касается денег, транзакций и блокировок, проверяется на PostgreSQL 19 с рабочей ролью
  без лишних прав, а не на SQLite и не на моках репозиториев.
- **Негативный контроль.** Защитные проверки снабжены тестом, который падает без них; оставшиеся без теста описаны
  в [покрытии защитных проверок](guard-coverage.md).
- **Нет пустых выборок.** `scripts/lint/test-discovery.py` доказывает, что фильтр Pest без совпадений даёт ошибку, а
  каждый выбранный набор содержит тесты; `release-candidate.sh` отклоняет свидетельства с нулём выполненных тестов.
- **Детерминизм.** Внедрение отказов использует `SeededFaultPlan` (сценарий + seed), тестовый драйвер —
  `DeterministicPaymentDriver` из [тестового пакета Billium](../../packages/testkit).
- **Общие векторы.** Векторы `fixtures/vectors/**` описаны в [fixtures/README.md](../../fixtures/README.md) и
  проверяются `scripts/spec/lint-vectors.py`; golden-файлы строит независимый оракул JCS, а не код реализации.

## Учения и сквозные проверки

```bash
docker compose run --rm toolchain vendor/bin/pest packages/core/tests/Drill/RollingUpgradeTest.php
docker compose run --rm toolchain vendor/bin/pest packages/core/tests/Feature/RuntimeRoleGrantsTest.php
docker compose run --rm toolchain vendor/bin/pest --filter='BillingRecoveryDrill|BillingFaultSuite|BillingSecurity'
docker compose run --rm -u 0:0 toolchain bash scripts/smoke/profile-matrix.sh
docker compose run --rm -u 0:0 toolchain bash scripts/quality/release-candidate.sh --local-only
```

`RollingUpgradeTest` запускает 4 старых воркера, expand, 2 новых рядом со старыми, прерванное и перезапущенное
заполнение, отдельную валидацию ограничений и повтор старым кодом. Конкурентность PostgreSQL и зафиксированные строки
реальные; поколения приложения и допуск полномочий — тестовые двойники.
