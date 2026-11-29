# Сторонние компоненты и лицензионная политика

Сводка зависимостей Billium и правил допуска лицензий.

## 1. Лицензионная политика

- **Собственные пакеты** (`axiomasoft/billium-contracts`, `axiomasoft/billium-core`, `axiomasoft/billium-server`,
  `axiomasoft/billium-testkit`): `proprietary` (AxiomaSoft).
- **Разрешённые сторонние лицензии:** `MIT`, `BSD-2-Clause`, `BSD-3-Clause`, `Apache-2.0`, `ISC`, `0BSD`, `MPL-2.0`,
  `Unlicense`, `CC0-1.0`, `PSF-2.0`, `Zlib`.
- **Запрещены** только-copyleft лицензии: `GPL-*` и `AGPL-*` без разрешительной альтернативы — только с явным
  согласованием юриста и владельца выпуска.

## 2. Зависимости PHP (`composer.lock`)

Все зафиксированные зависимости PHP (рабочие и dev) либо собственные (`proprietary`), либо под разрешительными
лицензиями (`MIT`, `BSD-3-Clause`, `Apache-2.0`).

### Пакеты с двойной лицензией, используемые на разрешительных условиях

Эти пакеты объявляют несколько лицензий, включая GPL, и используются строго на условиях **`BSD-3-Clause`**:

| Пакет | Объявленные лицензии | Выбранная лицензия |
|:--- |:--- |:--- |
| `nette/schema` | `BSD-3-Clause`, `GPL-2.0-only`, `GPL-3.0-only` | `BSD-3-Clause` |
| `nette/utils` | `BSD-3-Clause`, `GPL-2.0-only`, `GPL-3.0-only` | `BSD-3-Clause` |
| `nette/neon` (dev) | `BSD-3-Clause`, `GPL-2.0-only`, `GPL-3.0-only` | `BSD-3-Clause` |

## 3. Dart-пакет контрактов (`packages/contracts-dart/pubspec.lock`)

`packages/contracts-dart` — чистый пакет кодеков с одной прямой зависимостью времени выполнения (`crypto`,
`BSD-3-Clause`) и стандартными dev-зависимостями тестов и анализатора Dart.

## 4. Автоматическая проверка цепочки поставки

```bash
docker compose run --rm -u 0:0 toolchain bash scripts/quality/release-supply-chain.sh
```

Скрипт проверяет `composer.lock` и `packages/contracts-dart/pubspec.lock`, завершается с ненулевым кодом при
запрещённой или неизвестной лицензии и при неснятых блокирующих условиях выбранного профиля выпуска.
