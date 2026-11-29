# Происхождение — JCS-оракул

Эталонная реализация RFC 8785 (JSON Canonicalization Scheme) — независимый оракул слоя conformance. Golden-файлы в
`fixtures/golden/canon/` создаются только этим кодом; PHP- и Dart-SDK их никогда не перегенерируют.

Источник: https://github.com/cyberphone/json-canonicalization

Коммит: 32a48195b9b20fe67b1795e39e4509f14d860b45

Путь: `python3/src/org/webpki/json/`

- Дата загрузки: 2026-10-17 (UTC), из `https://raw.githubusercontent.com/cyberphone/json-canonicalization/32a48195b9b20fe67b1795e39e4509f14d860b45/python3/src/org/webpki/json/<file>`
- Лицензия: Apache-2.0 (`org/webpki/json/LICENSE`); `LICENSE.PSF` покрывает части, производные от кодировщика `json` CPython.

| Файл | sha256 |
|:--|:--|
| `org/webpki/json/Canonicalize.py` | 644508c81fa4afa50e8f6c7626a8cb6ddbd9515b39128c55484222ad336fad35 |
| `org/webpki/json/NumberToJson.py` | b8f78dab5bd7cf32cc620df39db18c8a55c777fa8acb69294d1a4d6702ee7e2a |
| `org/webpki/json/__init__.py` | 01ba4719c80b6fe911b091a7c05124b64eeece964e09c058ef8f9805daca546b |
| `org/webpki/json/LICENSE` | cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30 |
| `org/webpki/json/LICENSE.PSF` | af99833f38f9849acc41e2ca1de50a3cb266e712713efa6f377bae4befb16482 |

## Правила

- Вендорные файлы побайтно совпадают с источником на закреплённом коммите и не правятся.
- `oracle.py` — единственный код Billium здесь: `canonicalize(text: str) -> bytes` разбирает JSON-текст (отклоняя
  дубликаты ключей и неконечные числа) и вызывает исходный `canonicalize`.
- `org/__init__.py` и `org/webpki/__init__.py` — пустые маркеры пакетов (не из источника).
- Смена закрепления: заново скачать файлы, обновить эту таблицу и перепроверить каждый golden
  (`python3 conformance/runner/run.py --check-golden`).
