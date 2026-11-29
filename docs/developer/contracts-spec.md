# Контракты, спецификация и conformance

Пакеты PHP `axiomasoft/billium-contracts` и Dart `billium_contracts` реализуют один протокол. У каждого свой кодек. Совместимость проверяется на общих схемах и векторах.

```mermaid
flowchart LR
    Rev[specs/versions/0.2.0<br/>правила, схемы, коды, валюты] -. пояснения .-> Doc[docs/contracts/billium-contracts-v1.md]
    Rev --> PHPGen[export-php.py] --> PHP[packages/contracts]
    Rev --> DartGen[export-dart.py] --> Dart[packages/contracts-dart]
    Rev --> Vec[fixtures/vectors + golden]
    Vec --> Run[conformance/runner]
    PHP --> Run
    Dart --> Run
```

[Карта спецификации](../../specs/README.md) связывает нормативные входы с их производными. Если меняется поведение сразу двух SDK, начните с правила и тестового вектора.

Чтобы проверить клиентский код на полном сообщении, передайте байты одного из примеров в `Codec.decode` и сравните `digestOf` результата с полем `digest` в JSON. Штатные тесты PHP и Dart проверяют формат и встроенную контрольную сумму каждого JSON в `docs/contracts/examples/`. [Команда списания](../contracts/examples/payment-execute.json) · [Метрика вызовов API](../contracts/examples/usage-metric.json)

## Версии и идентификаторы протокола

- Каталоги `specs/versions/0.1.0/` и `specs/versions/0.2.0/` содержат две версии протокола до первого выпуска Billium. Текущая версия и значение `specRevision` для каждой записаны в [индексе версий](../../specs/versions/index.json). CI проверяет обе.
- Ревизия — нормативный текст: документы правил `01-money-wire.md` … `06-conformance.md` с маркерами
  `[BC-<AREA>-<NN>]`, JSON Schema 2020-12 в `schema/**`, реестр кодов ошибок `problem-codes.json`, таблица валют
  `currencies.json`, индекс правил `rules.json` и `revision.lock.json` — sha256 каждого файла.
- Файлы ревизии не правятся задним числом: lock фиксирует их байты. Изменение смысла — новая ревизия.
- `spec_rev` в `packages/contracts/composer.json` (`extra.billium.spec_rev`), `packages/contracts-dart/pubspec.yaml`
  (`billium.spec_rev`) и в ревизии должны совпадать (lockstep).
- Идентификаторы `BC-*`, `REQ-*`, `INV-*`, `SRC-*` в тексте ревизии — ссылки правил; `specs/requirements.json`
  хранит REQ/INV/SRC, чтобы `lint.py` разрешал каждую ссылку.

При добавлении версии создайте каталог `specs/versions/<версия>/` и сопоставьте его идентификатору протокола в `versions/index.json`. Поле `current` выбирает версию по умолчанию. Кодеки и действующие клиенты сверяют `specRevision` из сообщения с идентификатором в `revision.lock.json`. При проверке новой версии укажите её каталог в аргументе `--rev` генератора.

Вне ревизий в `specs/` лежат: реестр модулей `modules.json`, его схема, реестр замороженных идентичностей
`identities.json` со снимками, `type-map.json` (schema → PHP-класс → Dart-класс), OpenAPI сервера
`server/openapi.v1.json` и схема профиля развёртывания.

## Сгенерированные файлы

Генераторы по умолчанию пишут, с `--check` только сравнивают и завершаются с кодом 1 при расхождении. CI запускает
все генераторы в режиме `--check` (слой `derived`); сгенерированное руками не правят.

| Генератор | Что пишет | Из чего |
| --- | --- | --- |
| `scripts/spec/build-rules.py --rev <dir>` | `rules.json` | маркеры `[BC-…]` документов правил |
| `scripts/spec/build-lock.py --rev <dir>` | `revision.lock.json` | sha256 файлов ревизии и статус из README |
| `scripts/spec/build-golden.py --rev <dir>` | `fixtures/golden/**` | векторы и JCS-оракул (RFC 8785) |
| `scripts/spec/build-currencies.py` | `currencies.json` | SIX ISO 4217 List One (`sources/list-one.xml`) |
| `scripts/spec/build-codes-index.py` | `docs/contracts/problem-codes.md` | `problem-codes.json` |
| `scripts/spec/identities.py` | `specs/identities.json`, `specs/identities/snapshots/*` | ревизия, миграции, конфиг, маршруты |
| `scripts/spec/type-map.py` | `specs/type-map.json` | ревизия и публичные типы пакетов |
| `scripts/spec/export-php.py` | ресурсы и сгенерированные типы `packages/contracts` | ревизия (`export_common.py`) |
| `scripts/spec/export-dart.py` | `packages/contracts-dart/lib/src/generated/*.g.dart` | ревизия (`export_common.py`) |
| `scripts/spec/export-modules.py` | `packages/core/resources/modules.json` | `specs/modules.json` |
| `scripts/spec/check-server-api.py` | `specs/server/openapi.v1.json`, PHP wire-метаданные сервера, разделы `server-api-v1.md`, векторы формы | маршруты сервера и ревизия |

Проверки без записи:

| Скрипт | Что проверяет |
| --- | --- |
| `scripts/spec/lint.py <rev>` | соглашения схем, документы правил, коды ошибок, валюты, коды и политику квитанций в [реестре ошибок](../contracts/problem-codes.md) |
| `scripts/spec/lint-vectors.py --rev <rev>` | векторы, golden и `coverage.json` |
| `scripts/spec/check-module-compatibility.py` | `specs/modules.json` против кода: DAG, таблицы, порты, конфиг, миграции, события; разделы [modules.md](modules.md) и [data-model.md](data-model.md) |
| `scripts/spec/check-import-contract.py` | контракт внешнего импорта, `docs/import/source-mapping.json`, свидетельства передачи |
| `scripts/spec/check-import-fixtures.py` | матрица golden импорта, контрольные суммы, отсутствие имён продуктов |
| `scripts/spec/check-integration-readiness.py` | манифест `conformance/integration-readiness.json` и sha256 его артефактов |
| `scripts/lint/migrations.py` | правила миграций (см. [migrations.md](migrations.md)) |

После правки ревизии, векторов или реестра модулей запустите соответствующие генераторы без `--check` и
закоммитьте результат вместе с исходником.

## Корпус векторов

`fixtures/vectors/<set>/<name>.json` — один вектор (`id` = путь без `.json`), валидный по
`schema/conformance/vector.json`:

```json
{
  "id": "money/scale/parse-error-jpy-extra-fraction",
  "spec_refs": ["BC-MW-03", "BC-MW-07", "REQ-CON-02"],
  "profiles": ["php", "dart"],
  "given": {},
  "script": [{"op": "money.parse", "args": {"wire_text": "{\"amount\":\"1.0\",\"currency\":\"JPY\"}"}}],
  "expect": [{"error": {"code": "billium.money.scale_invalid"}}]
}
```

- `spec_refs` — хотя бы одна разрешимая ссылка на правило.
- `profiles`: `php` выполняет весь корпус, `dart` — срез кодеков.
- `expect` — по одному элементу на шаг: `{"ok": {…}}` (ключи — подмножество вывода, значения равны строго) или
  `{"error": {"code"}}`.
- `{"golden": "<путь>"}` вместо значения означает сравнение с файлом из `fixtures/golden/`.
- `control: "must-fail"` — контрольный вектор с заведомо неверным ожиданием; если он проходит, прогон красный.

Golden создаёт только оракул (`build-golden.py`); вывод SDK никогда не перезаписывает golden. Подробности форматов и
операций — [fixtures/README.md](../../fixtures/README.md).

## Conformance

`conformance/runner/run.py` запускает адаптеры (`conformance/adapters.json`) по протоколу JSON Lines и сравнивает
результаты с ожиданиями.

```bash
python3 -m unittest discover -s conformance/tests          # самопроверки раннера
python3 conformance/runner/run.py --check-golden           # оракул против golden
python3 conformance/runner/run.py --adapter php            # один адаптер
bash scripts/ci.sh --layer conformance                     # весь слой
```

Прогон зелёный, только если:

- множество непрошедших векторов равно baseline адаптера (`conformance/baseline/<adapter>.json`);
- каждый контрольный вектор упал (`fail`) во всех адаптерах;
- `spec_rev` ревизии, обоих пакетов и адаптера совпадают;
- у профиля есть адаптер и векторы, адаптер корректно завершился.

Статусы — `pass`, `fail`, `error`; пропусков нет. Отчёт (`conformance/reports/<adapter>.json`, в git не попадает)
не является заявлением о паритете PHP и Dart. Протокол и правила сравнения — [conformance/README.md](../../conformance/README.md).

Кроме кодеков, в `conformance/` есть проверки HTTP-сервера (`http/`), совместимости N/N−1 (`compatibility/`),
моста потребителей (`consumers/bridge/`) и импорта (`import/`).
