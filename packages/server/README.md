# axiomasoft/billium-server

HTTP/JSON-доставка Billium поверх ядра. Хост выбирает поддерживаемую композицию модулей и подключение PostgreSQL,
реализует порты аутентификации и авторизации сервера и явно применяет миграции ядра. Встроенный режим и HTTP
обслуживают одни и те же PHP API.

Композиция `ledger-only` принимает авторизованные внешние наблюдения и отвечает на запросы ledger; `remote-billium`
передаёт команды и восстановление модулю execution. `/billium/live` сообщает живость процесса, `/billium/ready` —
готовность конфигурации и совместимость установленной схемы.

- Руководство: [HTTP-сервер](../../docs/guide/server.md).
- Эксплуатация: [эксплуатация сервера](../../docs/operations/server.md).
- Справочник: [HTTP API v1](../../docs/contracts/server-api-v1.md).

```bash
vendor/bin/pest packages/server/tests
```
