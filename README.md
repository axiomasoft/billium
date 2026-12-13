# Billium

Модульная система операционного биллинга на Rust с PostgreSQL 19 и тонким клиентом для Laravel. Базовая реализация всех 46 срезов завершена; найденные локальные хвосты устранены и проверены. Выпуск GA требует внешней квалификации и формальной приёмки кандидата: [условия выпуска](TECH_DEBT.md), [результаты проверок](docs/release/local-hardening.md).

- [План разработки, оценки и выбор состава установки](plan/README.md)
- [Устройство ядра и точки расширения](plan/specs/09-clean-hexagonal-and-shared-primitives.md)
- [Миграция действующего Laravel-приложения](plan/migration-from-php.md)
- [Подключение AiFina](plan/aifina-integration.md)
- [Статус реализации](PROGRESS.md)
- [Сборка, конфигурация и эксплуатация сервера](docs/operations/server.md)
- [Паритет и приёмка выпуска](docs/release/parity.md)

Из корня репозитория проверить поставленные схемы, каталоги и OpenAPI можно командой `python3 tools/bin/check-contract-reference.py`. Достаточно Python 3 и стандартной библиотеки.

## CI

`.github/workflows/ci.yml` запускается на push и pull request в `main` и вручную. Порядок задач: фильтр изменённых
путей, затем быстрые проверки (workflow, rustfmt, clippy и rustdoc, cargo-deny и machete, `billium-ci lint`, свежесть
`ast-facts.json`, PHPStan и PHPUnit моста на PHP 8.4–8.6), затем параллельно тесты по шардам на закреплённых образах
PostgreSQL 19 и 17, проверка zero-skip, сочетания features через `cargo hack`, MSRV 1.99.1 и release-сборка сервера.
Обязательная проверка одна: `CI gate`. Шарды перечислены в `.github/scripts/rust-test-shard.sh`. Шарды `server`
устанавливают PHP и Composer-хост и запускают `#[ignore]`-тесты, поэтому zero-skip требует 0 пропущенных тестов.
Кэш Cargo сохраняется только из `main`.
