# Проба APNs и расширения уведомлений Iskra X

Для подписанной сборки `wtf.iskra.x` выберите окружение из профиля. У сборки для симулятора этот флаг завершится ошибкой. Проверка сверяет право `aps-environment` в подписи, точный App ID, срок и сертификат в обоих подписанных представлениях встроенного профиля. Корневые сертификаты берутся из системного хранилища Apple. Проверка работает локально и не регистрирует приложение в APNs. [APS Environment Entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/aps-environment) · [Apple TN3125](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)

Сборка для iPhone использует точный App ID `wtf.iskra.x` с Push Notifications. Локальная подпись использует `development`. Значение для другого подписанного профиля задаётся через `ISKRA_X_APNS_ENVIRONMENT`. Запуск приложения на физическом iPhone с аргументом `--verify-iskra-x-apns` ждёт ответ Apple и печатает только результат регистрации. Положительный ответ подтверждает получение токена. Для доставки реальных сообщений ещё нужен провайдер Iskra X, который отправляет нейтральные алерты в APNs. [Регистрация приложения в APNs](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns)

```sh
Apps/IskraX/verify-bundle.sh --require-apns development /path/to/IskraX.app
/usr/bin/python3 -B Apps/IskraX/NotificationLab/test_verify_apns_profile.py
```

Лаборатория собирается отдельно и запускается на временном симуляторе с другим Bundle ID. В ней нет SDK аккаунта, App Group и доступа к общей связке ключей. Перед `simctl push` приложение напрямую вызывает те же методы, которые собраны в подписанное `.appex`, и проверяет нейтральное содержимое, локальный дедлайн и `serviceExtensionTimeWillExpire`. Системную доставку вывода расширения сценарий сообщает отдельно. Для `simctl push` Apple документирует ограничение `mutable-content`. [Xcode 11.4 Release Notes](https://developer.apple.com/documentation/xcode-release-notes/xcode-11_4-release-notes)

```sh
cd Apps/IskraX/NotificationLab
xcodegen
work=$(mktemp -d)
xcodebuild -project IskraXNotificationLab.xcodeproj -scheme IskraXNotificationLab \
  -configuration Debug -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath "$work" build
bash run-simulator.sh "$work/Build/Products/Debug-iphonesimulator/IskraXNotificationLab.app" \
  com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro com.apple.CoreSimulator.SimRuntime.iOS-27-0
```
