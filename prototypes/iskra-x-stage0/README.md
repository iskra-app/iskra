# Прототипы Iskra X, этап 0

Опыты запускаются отдельно от приложения, на синтетических аккаунтах и данных. Каталог `policy` содержит только тесты. Формат `IXLAB001` и номер события в тесте реестра действуют внутри опыта. Их нельзя использовать для реальных комплектов или публикаций.

## Подписи, реестр и восстановление

```sh
cd prototypes/iskra-x-stage0/policy
cargo test --locked --release
```

Тесты проверяют верификацию NIP-01 при подмене автора, подпись скопированным nsec после удаления устройства и два подлинных взаимоисключающих обновления реестра. Опыт с комплектом требует файл, пароль и ключ, проверяет целостность заголовка и восстанавливает синтетический nsec с тем же npub. На чистой установке без доверенного ориентира старый подлинный комплект открывается. Вступление нового устройства в группу и доступ к Vault требуют отдельных проверок.

Опыт с каналом использует двух администраторов и две эпохи. Он проверяет отзыв разрешения на публикацию и доступ к новой записи после смены ключа. Актуальный манифест и ключи даны фикстурой. Распределение ключей через Marmot, видимость подписок по метаданным и анонимные взаимодействия остаются открыты.

Два дополнительных опыта проверяют выбранный общий nsec. `pairing.rs` моделирует два очных сканирования с помощью фиксированного профиля HPKE AuthPSK из RFC 9180. В первом сканировании доверенное устройство получает приглашение с одноразовым секретом и открытым ключом получателя. Во втором получатель проверяет подтверждение с ключом отправителя и ожидаемым npub. Между ними можно передать только зашифрованный nsec через недоверенный транспорт. Фикстура проверяет срок действия, подмену отправителя, получателя, npub и содержимого, а также повторную и одновременную доставку. QR-интерфейс и постоянная запись ключа в защищённое хранилище в опыт не входят. [HPKE](https://www.rfc-editor.org/rfc/rfc9180.html), [hpke-rs 0.8.0](https://docs.rs/hpke-rs/0.8.0/hpke_rs/).

В `recovery.rs` доверенный источник подписывает поколение, Root ID, npub и хеш точных байтов Kit вместе с одноразовым вызовом нового устройства. Ключ проверяющего источника известен отдельно от Kit. Опыт показывает, что свежесть ответа и свежесть сведений об аккаунте требуют разных гарантий. Он не вводит сервер, публичное раскрытие Root ID или формат Recovery Kit. [Результаты](<../../research_notes/Архитектура Искры этап 0/prototypes.md>).

В режиме восстановления без входа тест получает только чтение аутентифицированных сегментов архива. Проверена подмена сегмента. Дополнительный тест ротации передаёт новый nsec только устройству с действующим Device Key в доверенной вершине реестра. Получение вершины и установку ключа средствами ОС предстоит проверить отдельно.

## MDK и независимая реализация Amethyst

Понадобятся Apple Silicon, Python 3, Git, jq, curl, Cargo и `sandbox-exec`. Скрипт использует локальный relay geode из Amethyst и тестовый Blossom из его upstream-набора. Он проверяет зафиксированные checkout и блокирует внешние IP-соединения процессов стенда. Для производственной сети, реального провайдера медиа и мобильного push нужны отдельные прогоны.

```sh
lab=$(mktemp -d /private/tmp/iskra-x-stage0.XXXXXX)
(
set -e
git clone --depth 1 --branch v0.22.0 https://github.com/marmot-protocol/mdk.git "$lab/mdk"
git clone --depth 1 --branch v1.22.1 https://github.com/vitorpamplona/amethyst.git "$lab/amethyst"

curl -fsSL https://github.com/vitorpamplona/amethyst/releases/download/v1.22.1/amy-1.22.1-macos-arm64.tar.gz -o "$lab/amy.tar.gz"
curl -fsSL https://github.com/protocolbuffers/protobuf/releases/download/v33.2/protoc-33.2-osx-aarch_64.zip -o "$lab/protoc.zip"
(
  cd "$lab"
  printf '%s  %s\n' 7ebe25a4a9c108c4dd44bb7e6b0ba34709f8dce2ce3547c07975a646b1b40747 amy.tar.gz \
    5be1427127788c9f7dd7d606c3e69843dd3587327dea993917ffcb77e7234b44 protoc.zip | shasum -a 256 -c
)
mkdir "$lab/amy"
tar -xzf "$lab/amy.tar.gz" -C "$lab/amy"
unzip -q "$lab/protoc.zip" -d "$lab/protoc"
(
  cd "$lab/mdk"
  bash scripts/install-odin.sh "$lab/odin"
  ODIN="$lab/odin/odin" cargo build --locked -p wn-cli --bin wn --bin wnd
)

bash prototypes/iskra-x-stage0/interop.sh "$lab"
)
```

Результаты upstream-стенда в `$lab/amethyst/cli/tests/marmot/state-headless/results-*.tsv`. Для выборочного прогона передайте `ISKRA_INTEROP_CASES` со списком функций из upstream. Зависимые сценарии требуют подготовительные кейсы в том же прогоне. Порты можно задать через `ISKRA_TEST_RELAY_PORT` и `ISKRA_TEST_BLOSSOM_PORT`. Полная процедура использует два отдельных `wnd` и один `amy`, отдельные профили и локальные сервисы. Загруженные тестовые программы, данные и ключи остаются в приватном временном каталоге. В приложение они не включены.

Для отдельного прогона подключения и отзыва устройств с общим синтетическим nsec:

```sh
ISKRA_INTEROP_CASES='test_40_link_amy_new_to_wn_existing test_41_prelink_chat_reaches_amy test_42_link_wn_new_to_amy_existing test_44_amy_adds_wn_device_to_chats test_43_amy_removes_wn_device' \
  bash prototypes/iskra-x-stage0/interop.sh "$lab"
```

Для сквозного прогона в одной группе:

```sh
bash prototypes/iskra-x-stage0/interop.sh "$lab" --lifecycle
cargo test --manifest-path prototypes/iskra-x-stage0/policy/Cargo.toml --release --locked --offline recovery::
```

В сетевом прогоне проверяется состав MLS до и после отзыва. Оставшиеся устройства должны прочитать сообщение после исключения одного устройства. Затем администратор добавляет новый npub, удаляет прежний и публикует контрольное сообщение в новой эпохе. Стенд различает отсутствие сообщения в читаемом таймлайне и отказ рантайма старого аккаунта. Ротация состоит из отдельных MLS-действий. Root-авторизация ротации и Recovery Kit проверяются локальными тестами на отдельных синтетических секретах.

Для проверки отказа приватного маршрута на уровне подключения к реле:

```sh
/usr/bin/sandbox-exec -f prototypes/iskra-x-stage0/loopback.sb \
  python3 prototypes/iskra-x-stage0/relay-route-probe.py "$lab/mdk/target/debug"
```

Фикстура принимает SOCKS5-соединение и обрывает его. Клиент должен сообщить об ошибке. Любое TCP-подключение к отдельному локальному адресу реле приводит к провалу теста. Проверка относится к соединению с реле при выбранном SOCKS5. Маршрутизация DNS, Blossom, имён и резервных копий имеет отдельные точки интеграции.

### Защищённый DNS Blossom и политика неактивности

Патч применяется только к отдельной копии MDK на указанном выше коммите. Сначала подготовьте локальный стенд по командам выше. `lab` должен указывать на этот одноразовый стенд. Тест использует Python, OpenSSL, тестовый центр сертификации и стандартный loopback-профиль. Данные и тестовые сертификаты генерируются при запуске.

```sh
probe_dir="$PWD/prototypes/iskra-x-stage0"
(
  set -e
  cd "$lab/mdk"
  git apply --check "$probe_dir/mdk-stage0-policy.patch"
  git apply "$probe_dir/mdk-stage0-policy.patch"
  export ODIN="$lab/odin/odin"
  cargo build --locked -p wn-cli --bin wn --bin wnd
  test_binary=$(cargo test --locked -p marmot-app --lib --features test-policy-overrides \
    --no-run --message-format=json | jq -r \
    'select(.reason == "compiler-artifact" and .target.name == "marmot_app" and .profile.test) | .executable')
  test -x "$test_binary"
  /usr/bin/sandbox-exec -f "$probe_dir/loopback.sb" "$test_binary" \
    --exact tests::device_group::inactivity::iskra_inactivity_never_removes_even_legacy_devices
  /usr/bin/sandbox-exec -f "$probe_dir/loopback.sb" \
    python3 "$probe_dir/private-media-fixture.py" "$test_binary"
)
bash "$probe_dir/interop.sh" "$lab" --lifecycle-policy
bash "$probe_dir/interop.sh" "$lab"
```

`ISKRA_STAGE0_DOH_URL` и `ISKRA_STAGE0_DOH_IP` указывают лабораторный HTTPS-резолвер и его заранее известный числовой адрес. При настроенном `WN_SOCKS5_PROXY` запросы A и AAAA проходят по SOCKS5. MDK проверяет полученные ответы и использует числовой адрес с исходным именем для HTTPS. Фикстура проверяет успешный запрос, блокировку перенаправления на loopback-адрес, недоступный SOCKS5, недоверенный сертификат и неуказанный резолвер. Патч также сохраняет отметку неактивности, включает защиту первой записи и сохраняет явный отзыв. Настройки процесса и тестовый CA используются только в этом опыте. [RFC 8484](https://www.rfc-editor.org/rfc/rfc8484.html), [simple-dns 0.12.0](https://docs.rs/simple-dns/0.12.0/simple_dns/).

### Нативный кандидат OpenMLS

Прототип `pq-mls` закрепляет OpenMLS `d8f4c85cd43e8ee62723e4ba1d28ec618dd90562` и набор `0x0020` из `draft-ietf-mls-pq-ciphersuites-08`. На синтетических ключах он проверяет KeyPackage, Welcome, сообщения, Update, Remove и повторное вступление со свежим KeyPackage. Отдельная проверка отсекает классические KeyPackage и Welcome и KeyPackage с изменённой подписью. Ключи и учётные записи в памяти принадлежат только этому опыту. [Черновик IETF](https://datatracker.ietf.org/doc/html/draft-ietf-mls-pq-ciphersuites-08), [коммит OpenMLS](https://github.com/openmls/openmls/commit/d8f4c85cd43e8ee62723e4ba1d28ec618dd90562).

```sh
pq_dir="$PWD/prototypes/iskra-x-stage0/pq-mls"
cargo test --locked --release --manifest-path "$pq_dir/Cargo.toml"
cargo build --locked --release --manifest-path "$pq_dir/Cargo.toml" --target aarch64-apple-ios-sim
(
  cd "$pq_dir"
  cargo ndk -t arm64-v8a --platform 29 build --locked --release
)
cargo build --locked --release --manifest-path "$pq_dir/Cargo.toml" --target wasm32-unknown-unknown

# wasm-bindgen 0.2.130. playwright_module points to an installed Playwright module.
wasm="$pq_dir/target/wasm32-unknown-unknown/release/iskra_x_stage0_pq_mls.wasm"
wasm-bindgen --target web --out-dir "$lab/pq-browser" "$wasm"
/usr/bin/sandbox-exec -f "$pq_dir/../loopback.sb" node "$pq_dir/browser-probe.cjs" \
  "$playwright_module" "$lab/pq-browser"
```

Browser probe принимает путь к Chromium третьим аргументом, если Playwright настроен на другой установленный браузер. Сборка для Android использует NDK, указанный в [платформенной инструкции](platform/README.md). [Версия wasm-bindgen](https://github.com/wasm-bindgen/wasm-bindgen/releases/tag/0.2.130).

Проверка нижнего `cgka-engine` с этим же OpenMLS выполняется в отдельной чистой копии MDK на исходном коммите `6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b` в `$lab/mdk-pq`. Патч смены версии и RNG не комбинируется с патчем приватной сети в этом опыте.

```sh
probe_dir="$PWD/prototypes/iskra-x-stage0"
(
  set -e
  cd "$lab/mdk-pq"
  git apply --check "$probe_dir/mdk-draft08-rng.patch"
  git apply "$probe_dir/mdk-draft08-rng.patch"
  export ODIN="$lab/odin/odin"
  engine_test=$(cargo test --locked -p cgka-engine --features pq-ciphersuites-experimental \
    --test engine --no-run --message-format=json | jq -r \
    'select(.reason == "compiler-artifact" and .target.name == "engine" and .profile.test) | .executable')
  test -x "$engine_test"
  /usr/bin/sandbox-exec -f "$probe_dir/loopback.sb" "$engine_test" multi_suite::
)
```

[Исходники MDK v0.22.0](https://github.com/marmot-protocol/mdk/tree/6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b), [Amethyst v1.22.1](https://github.com/vitorpamplona/amethyst/releases/tag/v1.22.1), [стенд Amethyst](https://github.com/vitorpamplona/amethyst/tree/5b2b9e8afd8ccdfcf7b1e55232a088860045aead/cli/tests/marmot), [protoc v33.2](https://github.com/protocolbuffers/protobuf/releases/tag/v33.2).
