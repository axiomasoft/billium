# Контракты для Dart

С помощью `billium_contracts` клиент может проверить денежную сумму, прочитать типизированный ответ и вычислить digest сообщения по тем же правилам, что и PHP. За сетевой запрос, аутентификацию и хранение ключа команды отвечает приложение.

## Подключить пакет

Нужна Dart VM с SDK `^3.13.0`. Для пакета задано `publish_to: none`. Если приложение находится рядом с checkout Billium, добавьте локальную зависимость в `pubspec.yaml` и выполните `dart pub get` из каталога приложения.

```yaml
dependencies:
  billium_contracts:
    path: ../billium/packages/contracts-dart
```

## Прочитать сумму и разделить её

Пусть 10,00 USD нужно поровну разделить между тремя позициями. Метод распределяет целые минимальные единицы. При равенстве остатков преимущество получает более ранняя позиция, так что сумма частей совпадает с исходной.

```dart
import 'package:billium_contracts/billium_contracts.dart';

void main() {
  final total = Money.fromWire({'amount': '10.00', 'currency': 'USD'});
  final parts = const MoneyMath().allocate(total, ['1', '1', '1']);
  print(parts.map((part) => part.amount).join(', ')); // 3.34, 3.33, 3.33
}
```

Денежное значение хранится в `Money.minor` как `BigInt` в диапазоне int64. В JSON сумма должна быть строкой с точностью валюты. Если передать число `10.0`, разбор вернёт `ProblemException` с кодом `billium.money.scale_invalid`.

## Обмен с сервером

Перед отправкой согласуйте возможности установки. Например, `CapabilitiesNegotiator.checkTokenOverage` проверяет, поддерживает ли сервер нужную ревизию, единицу `token`, схему приёма, стратегию тарификации и модули для проводки. При `compatible == false` причины доступны в `reasons`.

Для согласованной ревизии используйте `Codec.forRevision(revision)`. Вызов `decode(jsonText)` проверяет схему и поля полученного сообщения, включая digest там, где контракт требует его проверки. Для тела ошибки используйте `decodeProblem`, для сериализации сообщения — `encode`. Публичные типы экспортируются из одного файла. [Экспорт библиотеки](../../packages/contracts-dart/lib/billium_contracts.dart) · [Справочник контрактов](../contracts/billium-contracts-v1.md) · [Доступные HTTP-операции](server.md)
