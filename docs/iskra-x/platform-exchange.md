# Проверка обмена между macOS и Android

Подписанное приложение Iskra X для macOS и подписанный Android APK на ARM64-эмуляторе используют два разных синтетических Root. У каждого клиента своя база SQLCipher и свой платформенный ключ. Оба клиента проверяют свежие вершины у одного HTTPS-свидетеля и используют основной и резервный WSS с закреплёнными TLS-сертификатами. Подготовьте подписанную Debug-сборку [по инструкции](../../IskraX/README.md#отдельная-iskra-x-для-macos) и Android APK с инструментальными тестами из соседнего репозитория `iskra-android`.

Поднимите три независимых loopback-процесса `scripts/iskra-x-wss-fixture.py` из Android-репозитория. Два процесса обслуживают WSS, третий запускается с `--witness <iskra-x-witness> <state-directory>`. Выпустите синтетический сертификат для `relay-fixture.invalid`. Для Android пробросьте все три порта отдельному тестовому эмулятору через `adb reverse`. Поля `relay`, `address`, `ca_der` и `fingerprint` задают WSS-адрес, числовой адрес, DER сертификата CA в Base64 и SHA‑256 этого DER. Оба описания WSS указывают на разные порты. Дескриптор свидетеля содержит `origin`, `address`, `ca_der` и публичный `key`, полученный через `provision-live`. Все числовые адреса здесь используют `127.0.0.1` с портом соответствующего URL.

Mac запускает один процесс на фазу. Сохраните один UUID на весь прогон.

```sh
probe_id=$(uuidgen)
mac_app=/absolute/path/to/IskraX.app/Contents/MacOS/IskraX
"$mac_app" --probe-iskra-x-platform-exchange seed "$probe_id" > apple-seed.jsonl
```

Android запускает отдельные фазы инструментального `GroupAdmissionTest#nativeAdmissionBetweenSeparateAndroidDevices` с `iskraXAdmissionRole=guest` и `iskraXApplePeer=true`.

```sh
adb -s "$android_emulator" shell am instrument -w \
  -e class 'wtf.iskra.x.GroupAdmissionTest#nativeAdmissionBetweenSeparateAndroidDevices' \
  -e iskraXAdmissionRole guest -e iskraXApplePeer true \
  -e iskraXAdmissionPhase seed \
  wtf.iskra.x.dev.test/androidx.test.runner.AndroidJUnitRunner
```

1. Возьмите `root` и `ledger` из первой строки Mac-вывода. Android сохраняет `root.txt` и `ledger.json` в `no_backup/iskra-x-admission-lab/public`, доступном через `run-as wtf.iskra.x.dev` на тестовом эмуляторе. Для обоих Root выполните `provision-live` и `publish-live` на том же свидетеле. Сохраните публичный ключ свидетеля для каждого дескриптора отдельно.
2. Передайте Android `relay.json`, `backup-relay.json` и его `witness.json` в `no_backup/iskra-x-admission-lab`. Запустите фазу `prepare`. Она сохраняет публичную карточку Device в `public/card.json` и её отпечаток в `public/card-fingerprint.txt`.
3. Передайте Mac JSON через stdin фазы `invite`. Поля `relay` и `backup` содержат объекты двух WSS-маршрутов. Поля `witness`, `peer_card`, `peer_fingerprint` и `peer_root` содержат строку дескриптора свидетеля Mac, строку карточки Android, отдельно сверенный отпечаток и точный Root Android. Первая строка ответа содержит `room`, `card` и `fingerprint`. Передайте последние два значения Android как `peer-card.json` и `peer-card-fingerprint.txt` в тот же каталог. Выполните фазу `accept` и сверьте `public/room.txt` с `room` от Mac.
4. Выполните фазы `stage` и `retry` на Mac с интервалом хотя бы в одну секунду для сохранённой задержки повтора SDK. Оба WSS отбрасывают кадр на `/drop-before-ack`, затем основной принимает повтор. Найдите идентификатор в `ACK WITHHELD`. Строки `WIRE` для этого идентификатора на обоих WSS должны содержать одинаковый SHA‑256 полного подписанного JSON и повториться на основном WSS после `retry`. Выполните фазу `receive` на Android. Она проверит ожидаемый текст, Root отправителя и отсутствие второго применения.
5. Остановите основной WSS. На Android выполните `queue`, остановите тестовое приложение и выполните `deliver_queued`. Ожидается один новый `EVENT` на резервном WSS. Фаза `receive` на Mac проверяет Android Root, текст и отсутствие второго применения.
6. Остановите оба WSS и свидетеля. Фазы `reopen` на обеих платформах открывают полученную историю офлайн. Завершите прогон Mac-фазой `clean`, которая удаляет записи только этого UUID. Удалите копию синтетического эмулятора и ключи лабораторного CA.

На подписанном macOS и Android ARM64 подтверждены один и тот же MLS Welcome, передача текста в обе стороны, точный повтор кадра после сбоя, сохранённая очередь, резервный WSS, дедупликация и перечитывание обеих историй при остановленных сетевых процессах. Для Android использован нативный SDK `9ffd595`. Apple Debug собран из `84af224` с лабораторной точкой входа и ранее собранной подписанной библиотекой SDK. Публичная эксплуатация и доставка в фоне требуют отдельных прогонов.

## Исключение Android-устройства

В отдельном прогоне оставьте оба WSS и свидетеля доступными после первого `receive` на Android. Запустите фазу `remove` на Mac и `after_removal` на Android. Mac проверяет владельца и прежний Device по подтверждённому составу, выполняет MLS Remove, увеличивает эпоху ровно на одну и подтверждает одну публикацию в активной комнате с одним оставшимся участником. Сравните `MLS ROUTE` прежнего и нового зашифрованного кадра. После удаления прежний Device запрашивает на обоих WSS только старый адрес `MLS QUERY`, получает ноль новых сообщений и сохраняет прежнюю историю. Проверка на подписанных клиентах прошла. На удалённом Device локальная проекция комнаты сохраняет прежнюю эпоху и статус. Текущая политика отправляет управляющее обновление оставшимся участникам.
