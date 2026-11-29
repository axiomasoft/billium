# Conformance

Межъязыковое доказательство того, что PHP- и Dart-пакеты `billium-contracts` ведут себя так, как говорит ревизия
спецификации. PHP и Dart делят только ревизию `specs/versions/<версия>/` и корпус `fixtures/`; раннер написан на
Python 3 и работает в образе toolchain.

```bash
python3 -m unittest discover -s conformance/tests -v      # самопроверки раннера
python3 conformance/runner/run.py --check-golden          # оракул против golden
python3 conformance/runner/run.py --adapter php           # один адаптер
bash scripts/ci.sh --layer conformance                    # весь слой
```

## Состав

| Путь | Содержимое |
| --- | --- |
| `runner/run.py` | CLI и оркестрация; `protocol.py` (процесс адаптера, проверка сообщений), `vectors.py` (загрузка, golden, сравнение), `gate.py` (baseline, lockstep, проверка golden) |
| `oracles/jcs/` | вендорный оракул RFC 8785 от cyberphone, закреплён в `PROVENANCE.md`; единственный код Billium — `oracle.py`: `canonicalize(text) -> bytes` |
| `adapters.json` | имя адаптера → команда, запускается из корня репозитория в образе toolchain |
| `adapters/<name>/` | адаптеры PHP и Dart |
| `baseline/<adapter>.json` | известные непрошедшие векторы (сейчас пусто) |
| `reports/<adapter>.json` | отчёт прогона; в git не попадает |
| `tests/` | самопроверки `unittest` с `fake_adapter.py` |
| `http/` | HTTP-conformance сервера ([README](http/README.md)) |
| `compatibility/` | совместимость клиентов N / N−1 ([README](compatibility/README.md)) |
| `consumers/bridge/`, `import/`, `clients/` | мост потребителей, поведение импорта, тестовые клиенты |

[Манифест интеграционной готовности](integration-readiness.json) закрепляет проверенные файлы и границы локальных свидетельств. [Манифест учений импорта](import/migration-drill-manifest.json) задаёт набор сценариев для `scripts/drills/integration-migration.sh`. Для интерпретации результатов используйте [руководство оператора](../docs/operations/integration-readiness.md).

## Протокол

JSON Lines, одно сообщение на строку; stderr — только диагностика.

1. раннер → `{"type":"start","protocol":1}`; адаптер → `{"type":"ready","adapter","spec_rev","ops"}`
2. раннер → `{"type":"config","profile"}`; адаптер → `{"type":"ok"}`
3. на каждый вектор профиля: раннер → `{"type":"run","id","given","script"}` (без `expect`); адаптер →
   `{"type":"result","id","outputs"}` с `{"ok": …}` или `{"error": {"code","detail"}}` на шаг
4. раннер → `{"type":"stop"}`; адаптер завершается с кодом 0.

Каждое сообщение в обе стороны проверяется по `schema/conformance/adapter-message.json`.

## Статусы

`pass`, `fail`, `error`; пропусков нет.

| Статус | Когда |
| --- | --- |
| `fail` | вывод отличается от `expect`, неверная длина вывода, или шаг использует операцию, не объявленную в `ready.ops` (вектор не отправляется) |
| `error` | падение или выход адаптера, таймаут (10 с на вектор, `--timeout`), не-JSON или невалидное сообщение, несовпадение id, невалидный файл вектора, отсутствующий или испорченный golden |

После `error` процесс адаптера убивается и перезапускается для следующего вектора. Если адаптер не стартует, все
оставшиеся векторы — `error`.

## Сравнение

`ok` сравнивается частично на верхнем уровне: ключи `expect.ok` — подмножество ключей вывода, значения равны строго
(`1`, `1.0` и `true` различаются; вложенные объекты и массивы сравниваются целиком). У `error` сравнивается `code`,
`detail` — диагностика. Значение `{"golden": "<set>/<name>.<ext>"}` заменяется файлом из `fixtures/golden/` (UTF-8 без
BOM, ровно один завершающий LF, который отбрасывается); golden `.json` сравнивается как JSON-значение.

## Когда прогон красный

Отчёт — `{evidence_class: "contracts-conformance", adapter, spec_rev, counts, results, violations}`; он не заявляет
exactly-once и паритет PHP/Dart. Прогон зелёный, только если `violations` пуст:

- **Baseline**: множество непрошедших векторов равно id из baseline. Непрошедший вектор без записи или запись, чей
  вектор прошёл или исчез, — красный. Записи содержат `id, reason, owner, since, issue`. Нет файла — пустой baseline.
- **Контрольные векторы**: `control: "must-fail"` обязан закончиться `fail` во всех адаптерах. Прошедший контроль —
  красный; контроль с `error` — тоже. Профиль без контрольного вектора — красный.
- **Lockstep**: `revision` в `revision.lock.json`, `extra.billium.spec_rev` в `packages/contracts/composer.json`,
  `billium.spec_rev` в `packages/contracts-dart/pubspec.yaml` и `ready.spec_rev` адаптера равны.
- **Нет предмета**: нет команды адаптера, нет векторов профиля, адаптер не завершился с 0 после `stop`.

## Golden и оракул

`run.py --check-golden` воспроизводит каждый golden в `fixtures/golden/canon/` вендорным оракулом и краснеет при
расхождении, при golden без вектора или если ничего не проверено. Поля, выводимые оракулом:
`canon.canonicalize` / `envelope.roundtrip` → `text`; `canon.digest` / `envelope.decode` → `digest` (`sha256:` +
SHA-256 канонической формы без верхнеуровневого `digest`). Контрольные векторы пропускаются. Golden создаёт только
оракул (`scripts/spec/build-golden.py`); вывод SDK его не перегенерирует.
