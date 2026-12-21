# Проверки перед выпуском Billium

## Локальные срезы

Реализация и доказательства собраны в [hardening handoff](docs/release/local-hardening.md).
Здесь не подменяются локальными тестами производственная квалификация или приёмка
на чистом SHA кандидата. Статусы карточек в `PROGRESS.md` автоматически не повышаются.

| Срез | Реализовано | Проверяемый путь |
|---|---|---|
| P3.4a | Замена налогового снимка, immutable publication/frontier с CAS, актуальный policy pin, multi-invoice credit и обе release policies | `usage_correction_smoke`, `tax_policy_frontier` |
| P4.1 | Donor per-part tax rounding, positive correction, void/reissue, Act/UPD и сохранение истории | `document_numbering` |
| P4.2 | Durable delivery, orphan retention/cleanup, stale/replaced render fencing, потерянный ответ, asset allow-list, redaction и grant expiry | `document_numbering`, signed `host_spi`, `laravel_documents` |
| P5.2 | Nonterminal/partial/exceptional callback material, реальные cash effects отдельно от exposure, финансовый hold и evidence-bound resolution | `callback_states`, `callback_material`, `callback_custody` |
| P5.3 | Durable bounded backoff, независимая correction policy, stable correction basis, exceptional provenance и immutable external confirmations | `fiscal_smoke`, `fiscal_provenance` |
| P5.4 | Guarded saved-method charge, capped backoff с deterministic donor jitter, owner fences, advisory signals и signed SPI | `dunning_charge`, `host_spi` |
| P6.1 | Vector 009 и проверки валидатора и проектора потребителя; это не durable consumer runtime | [consumer qualification](docs/release/consumer-qualification.md) |
| P8.3 | Capture → смена writer через production CLI → refund по исходному binding → PG restart → сверка → epoch-3 replay | `authority_cutover` |

Optional decline classification и запуск scheduled jobs остаются host extension points,
как у донора. Storage adapter обязан реализовать irreversible tombstone и реальное
истечение read grant; core не может обещать это за произвольное внешнее хранилище.
Статус delivery `signed` — бизнес-статус получателя, не архив проверенной ЭП.
Act/UPD здесь не означают XSD ФНС или налоговый учёт потребителя.

## Финальная локальная проверка

Все scoped review, включая callback R2, одобрены; независимый объединённый gate
пройден на неизменном content digest. Phase GREEN: 129 Rust tests passed,
0 failed, 0 ignored; PHPStan и PHPUnit также пройдены. Найденные локальные
реализационные хвосты закрыты; доказательства сохранены в handoff.
Для формальных §6 gate-пунктов P3.4a, P4.1/P4.2,
P5.1a/b, P5.2a/b, P5.3, P5.4a/b и P6.1a требуется независимый запуск
на одном чистом SHA кандидата. Working-tree evidence содержит content digest,
а не выдуманный candidate SHA. Создание коммита требует отдельного разрешения владельца.

## Внешние условия выпуска

Эти условия требуют действий владельцев соответствующих систем, а не новых
заглушек или ослабления проверок внутри Billium.
Идентификаторы сохранены из pinned consumer readiness report; это не нумерация
локальных фаз Rust-плана.

| Gate | Владелец и условие закрытия |
|---|---|
| `GATE-EXT-SOURCE-EXPORT-APPROVAL` | Владелец исходной установки: разрешённый подписанный экспорт и зафиксированный scope |
| `GATE-EXT-SOURCE-HOST-FREEZE` | Source operator: остановка writers/egress, freeze certificate, tail и retention evidence |
| `GATE-EXT-TARGET-RECONCILE` | Migration owner: акт сверки реального source/target на одном watermark без необъяснённой дельты |
| `GATE-EXT-AUTHORITY-ACTIVATION` | Deployment authority: подписанная retirement/activation цепочка для выбранной установки |
| `GATE-EXT-CONSUMER-RUNTIME` | Владельцу системы учёта предстоит завершить durable ingress/ACK/quarantine/replay и выполнить E2E-21/F14, restart и closed-period recovery |
| `GATE-EXT-PSP-QUALIFICATION` | Владелец конкретного PSP/fiscal adapter: квалификация реального sandbox/provider, включая неизвестный исход и повтор |
| `GATE-EXT-OPS-RETENTION-POLICY` | Operations/storage owner: утверждённые retention, tombstone, grant-expiry и recovery правила с эксплуатационным evidence |
| `GATE-PHASE-P9-INDEPENDENT-REVIEW` | Release owner: независимая приёмка и подписанный пакет на одном approved candidate SHA |

У проверенного потребителя подтверждены domain/application проверки, но не полноценный
durable FinBridge consumer. Нужна реализация upstream runtime, а не только
credentials: [точный проверенный commit и ограничения](docs/release/consumer-qualification.md).
В рамках этого репозитория запрещено обходить эту границу прямой записью в БД потребителя.
