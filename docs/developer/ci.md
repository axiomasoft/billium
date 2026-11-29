# Проверки в CI

Состав проверок кода задаёт [scripts/ci.sh](../../scripts/ci.sh). [Workflow GitHub Actions](../../.github/workflows/ci.yml) выбирает нужные шаги, делит тесты PostgreSQL на части и собирает отчёт. Перед разбором ошибки скопируйте имя шага из упавшей задачи. Например, для тестов PostgreSQL запустите из корня репозитория:

```bash
docker compose run --rm toolchain bash scripts/ci.sh --list-steps
docker compose run --rm toolchain bash scripts/ci.sh --step php-pg
```

## Когда запускается

- **Pull request и push в `main`** — `ci.sh --affected <base>...<head>` по `tests/zones.json` сопоставляет
  изменённые пути со слоями. Изменения в `.github/`, `scripts/ci*`, `docker/` или `compose.yaml` выбирают все слои.
  Невыбранная задача отмечается как пропущенная, и gate считает пропуск успехом.
- **Ручной запуск** (`workflow_dispatch`) выбирает всё. Параметр `only` сужает запуск до названных задач или ячеек
  матрицы, например `php-pg:3 conformance-integration derived`. Допустимые имена: `lint`, `derived`, `dart`,
  `toolchain`, `workflows`, любой шаг `ci.sh` и `php-pg:<shard>`. Так проверяют исправление на упавших ячейках:
  «Re-run failed jobs» повторяет старый коммит и исправление не проверяет.
- Push в другие ветки CI не запускает — для них используйте ручной запуск.

```bash
gh workflow run ci.yml --ref <branch>
gh workflow run ci.yml --ref <branch> -f only="php-pg:3 conformance-integration"
```

## Граф задач

```mermaid
flowchart LR
    changes[Changes] --> workflows[Workflow lint]
    changes --> lint[Layer lint] & derived[Layer derived] & dart[Layer dart] & toolchain[Toolchain image]
    changes --> quality["Quality ×3<br/>Pint · Rector · Packman contracts"]
    changes --> analyse["Analyse ×2<br/>composer validate · PHPStan"]
    analyse --> unit["Unit ×2<br/>PHP 8.4 · 8.5, SQLite"]
    analyse --> pg["PostgreSQL ×8 шардов"]
    analyse --> serial[PostgreSQL serial]
    analyse --> smoke["Smoke ×2<br/>consumer · server install"]
    analyse --> conformance["Conformance ×3<br/>vectors · server · integration"]
    unit & pg & serial --> report[Test report]
    workflows & lint & derived & dart & toolchain & quality & analyse & unit & pg & serial & smoke & conformance & report --> gate{{CI gate}}
```

| Задача | Что запускает | Почему отдельно |
|---|---|---|
| Changes | `ci.sh --affected` по `tests/zones.json`, затем `scripts/ci/select-jobs.py` | Изменение запускает только те слои, на которые может повлиять. |
| Analyse | `php-validate`, `php-phpstan` | Тесты ждут их: при невалидном манифесте или ошибке типов результаты тестов бессмысленны. |
| Quality | `php-pint`, `php-rector`, `php-contracts` | Стиль, рефакторинг и дрейф контрактов блокируют слияние, но не тесты. |
| Workflow lint | actionlint, zizmor | Проверка самого workflow, закреплённых actions и прав. |
| Layer lint / derived / dart | `ci.sh --layer …` | Проверки Python и Dart без базы данных. |
| Unit | `php-unit` (Pest без группы `pg`, SQLite) | PHP 8.4 — поддерживаемая версия; PHP 8.5 заранее показывает будущие поломки. |
| PostgreSQL shard 1–8 | `php-pg` с `BILLIUM_TEST_SHARD=i/8` | Тесты группы `pg` распределены по времени выполнения. |
| PostgreSQL serial | `php-pg-serial` | Эти тесты читают горизонт транзакций всего кластера и должны идти одни. |
| Smoke | `php-smoke-consumer`, `php-smoke-server` | Установка пакетов в пустые проекты. |
| Conformance | `conformance-vectors`, `-server`, `-integration` | Три группы без общего результата сборки. |
| Toolchain image | сборка `docker/toolchain` и запуск его инструментов | Только при изменениях `docker/` или `compose.yaml` и при ручном запуске. |
| Test report | объединение JUnit и покрытия | Одна сводка по всем тестовым задачам. |
| CI gate | проверка результатов всех `needs` | Единственная обязательная проверка статуса. |

Каждая задача, которой нужен PostgreSQL, запускает сервис `postgres` из `compose.yaml` (те же роли и одноразовая
настройка, что и локально) и получает собственный кластер, так что задачи не делят lease тестового набора.

## Шардирование

`php-pg` передаёт Pest `--shard=<i>/<n>`. `tests/.pest/shards.json` хранит время по классам, и Pest раскладывает
классы так, чтобы каждый шард получил примерно одинаковое время. Классы, которых нет в файле, раздаются по кругу, а
Pest печатает `WARN` об устаревшем файле. Обновление — один прогон группы `pg` со сбором времени на локальной базе:

```bash
PACKMAN_TEST_DESTRUCTIVE_OPT_IN=1 PACKMAN_TEST_DB_PER_PROCESS=1 \
  vendor/bin/pest --group=pg --exclude-group=pg-serial --parallel --update-shards
```

Число шардов — `PG_SHARDS` в workflow. Каждый шард запускает 8 воркеров Pest (`BILLIUM_TEST_PROCESSES`), у каждого
своя база.

## Отчёты и покрытие

Тестовые шаги пишут JUnit в `BILLIUM_TEST_REPORTS`, если переменная задана. Каждая тестовая задача печатает в сводку
таблицу счётчиков и самые медленные тесты (`scripts/ci/test-report.py`) и выгружает отчёты; задача `Test report`
объединяет их.

Покрытие (pcov, `BILLIUM_TEST_COVERAGE=1`) считается на push в `main` и при ручном запуске; в pull request оно
пропускается. `scripts/ci/merge-coverage.php` объединяет файлы `.cov` задач
штатным merger-ом php-code-coverage. Артефакт `coverage` содержит `clover.xml` и HTML-отчёт, сводка показывает итоги
по строкам, методам и классам.

Упавшие задачи smoke и conformance выгружают `build/**/*.log` и `build/**/*.json` как `diagnostics-<step>`: логи
учений — единственная запись о том, что пошло не так.

## Гигиена

- Actions закреплены по SHA коммитов, образ actionlint — по digest. Локальные actions подключаются в форме
  `uses: $/.github/actions/setup`; `.github/actionlint.yaml` глушит actionlint 1.7.12, который этот синтаксис ещё не
  знает.
- У workflow нет прав по умолчанию. Задачи получают `contents: read`, checkout не сохраняет учётные данные.
- Новый push отменяет устаревший запуск той же ветки или pull request; в `main` вердикт сохраняется для каждого
  коммита.
- [Настройка окружения](../../.github/actions/setup/action.yml) готовит зависимость Composer из соседнего каталога на версии `PACKMAN_REF`, устанавливает PHP и пакеты из lock-файла, инструменты Python и закреплённый Dart SDK. Задачи PostgreSQL дополнительно готовят базу и раздельные роли.
- Кэши PHPStan, Rector и Pint сохраняются между запусками; каждый инструмент сам сбрасывает кэш при изменении
  конфигурации или зависимостей.
- Бенчмарки (`scripts/bench`) и мутационное тестирование в обычный CI не входят.
