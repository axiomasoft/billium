# Эталоны Billium

Документы и фикстуры в этом каталоге описывают границу Billium. Реализации подписчиков и их внутренние модели данных остаются в репозиториях самих подписчиков.

| Материалы | Для чего нужны |
|---|---|
| [PHP Billium](01-php-billium-inventory.md) | Историческая инвентаризация. Проверенные 153 таблицы и 34 миграции приведены в [реестре](../../contracts/reference/billium/specs/modules.json) на `a3910f4`. |
| [Типы и кодеки](02-wire-types.md) | Правила представления денежных сумм, идентификаторов, времени и ошибок. |
| [Интеграция коммерческих хостов](03-commercial-host-contracts.md) | Плательщики, квоты, тарификация превышений и повторная доставка фактов. |
| [Границы ответственности](../00-ARCHITECTURE-BOUNDARY.md) и [каталог примитивов](../specs/09-clean-hexagonal-and-shared-primitives.md) | Архитектурные ограничения и выбор готовых реализаций. |
| [Приём фактов FinBridge](../accounting-integration.md) | Все десять видов фактов, экономическая идентичность, подтверждение, карантин и сверка. |

## Совместимость

| Образец | Что проверять |
|---|---|
| [Факт производителя](schemas/billium-accounting-fact.v1.schema.json) и [контрольная схема подписчика](schemas/finbridge-accounting-fact.v1.schema.json) | Совместимость `billium.accounting.fact.v1` по обеим схемам. У каждой собственный идентификатор. |
| [Баланс](schemas/billium-reconciliation-account-balance.v1.schema.json) | Срез `billium.reconciliation.subledger_balance.v1` на заданном курсоре. |
| [Наблюдение](schemas/billium-payment-observation.v1.schema.json) | Входное сообщение `payment.observation.v1`. |
| [Эталоны RFC 8785](schemas/rfc8785-jcs-and-source-fact-ref-vectors.json) | Для `JCS-FINBRIDGE-SOURCE-FACT-REF-009` сравнить исходный счёт, повтор на курсоре 99012 и конфликт на 99013. [Порядок проверки](../../docs/release/parity.md). |

Исходные идентификаторы схем, названия полей и содержимое эталонов сохраняются побайтно. Проверка `python3 tools/bin/check-contract-reference.py` сверяет [манифест](../../contracts/reference/billium/manifest.json) локально.
