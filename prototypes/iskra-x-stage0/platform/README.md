# Проверка платформ MDK 0.22.0

Проверки используют изолированный каталог, локальный тестовый корень и пустое хранилище секретов. Swift-тест не запускает синхронизацию. Бинарные пакеты взяты из релиза `marmotkit-v0.22.0`, исходный код зафиксирован на `6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b`. Apple-артефакты содержат экспортёры телеметрии и используются только для проверки платформы. [Релиз](https://github.com/marmot-protocol/mdk/releases/tag/marmotkit-v0.22.0)

## Swift и Kotlin

Из этого каталога запустите команды в Bash. Нужен Xcode с iOS SDK. Загрузка и распаковка трёх архивов занимают около 240 МБ плюс распакованные файлы.

```bash
set -euo pipefail
probe_dir="$PWD"
probe_tmp="$(mktemp -d)"
release_url=https://github.com/marmot-protocol/mdk/releases/download/marmotkit-v0.22.0
cd "$probe_tmp"

fetch_release() {
    local platform="$1" digest="$2"
    local archive="marmotkit-$platform-0.22.0.zip"
    curl -fsSL "$release_url/$archive" -o "$archive"
    printf '%s  %s\n' "$digest" "$archive" | shasum -a 256 -c -
    unzip -q "$archive"
}

fetch_release macos 91ff47a3c13dfb05423b029ff9c87876067bd0ce8da372d6ca1ed26e25939d52
fetch_release ios 055ec1a8b71946a5f8ed3fff3b9b69b89822194ab1c966ce4f6ca529b07745a2
fetch_release android bc28708518196ece4dbcde53f783e587dc82ee50efefeb4df3f1bbb42e584e6b

build_swift() {
    local bundle="$1" slice="$2" sdk="$3" triple="$4" output="$5"
    local input="marmotkit-$bundle-0.22.0"
    local native="$input/MarmotKit.xcframework/$slice"
    xcrun --sdk "$sdk" swiftc -target "$triple" -sdk "$(xcrun --sdk "$sdk" --show-sdk-path)" \
        -module-cache-path "$probe_tmp/module-cache" -I "$native/Headers" \
        "$input/MarmotKit.swift" "$probe_dir/AppleSmoke.swift" "$native/libmarmot_uniffi.a" \
        -framework Security -framework SystemConfiguration -o "$output"
    xcrun vtool -show-build "$output"
}

build_swift macos macos-arm64 macosx arm64-apple-macos15.0 apple-smoke-macos
./apple-smoke-macos
build_swift ios ios-arm64 iphoneos arm64-apple-ios18.0 apple-smoke-device
build_swift ios ios-arm64-simulator iphonesimulator arm64-apple-ios18.0-simulator apple-smoke-simulator
```

На macOS тест создаёт рантайм без аккаунта, получает `RuntimeBusy` при втором открытии того же корня и проверяет повторное открытие после `shutdownAndClose()`. Для iOS команды компилируют и линкуют исполняемый файл без app bundle. Установка, Keychain, APNs и NSE требуют отдельной подписанной сборки.

В той же оболочке проверьте Kotlin-компиляцию. Пути ниже соответствуют проверенной конфигурации с Homebrew Gradle 9.8.1, JDK 21, Kotlin 2.4.10, Android SDK 37.0 и NDK 29.0.14206865.

```bash
gradle_lib=/opt/homebrew/opt/gradle/libexec/lib
android_sdk=/opt/homebrew/share/android-commandlinetools
ndk_bin="$android_sdk/ndk/29.0.14206865/toolchains/llvm/prebuilt/darwin-x86_64/bin"
sdk_jar="$android_sdk/platforms/android-37.0/android.jar"
bundled_kotlin=marmotkit-android-0.22.0/kotlin
annotation=annotation-jvm-1.9.1.jar
curl -fsSL "https://dl.google.com/dl/android/maven2/androidx/annotation/annotation-jvm/1.9.1/$annotation" -o "$annotation"
printf '%s  %s\n' 1e343917ebf27ba96fe4dc52b1cad7fd32b738fbc6355bb6cd5b3b305d7212d0 "$annotation" | shasum -a 256 -c -
compile_cp="$sdk_jar:$probe_tmp/$annotation:$gradle_lib/kotlin-stdlib-2.4.10.jar:$gradle_lib/kotlinx-coroutines-core-jvm-1.10.2.jar:$gradle_lib/plugins/jna-5.17.0.jar"
find "$bundled_kotlin" -name '*.kt' >kotlin-sources.txt
printf '%s\n' "$probe_dir/AndroidSmoke.kt" >>kotlin-sources.txt
/opt/homebrew/opt/openjdk@21/bin/java -Xmx2g -cp "$gradle_lib/*" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler \
    -no-stdlib -no-reflect -jvm-target 17 -classpath "$compile_cp" -d android-smoke.jar @kotlin-sources.txt
for abi in arm64-v8a armeabi-v7a x86_64 x86; do
    printf '%s\n' "$abi"
    "$ndk_bin/llvm-readelf" -h -lW "marmotkit-android-0.22.0/jniLibs/$abi/libmarmot_uniffi.so" | rg 'Machine:|LOAD'
done
```

JAR проверяет сигнатуры привязок. Отдельная проверка `llvm-readelf` подтверждает архитектуры и выравнивание сегментов JNI-библиотек. Для запуска на устройстве нужны обычная Android-упаковка, JNA для Android, `MarmotAndroid.initialize(context)` и instrumentation-тест.

## Rust из исходного кода

Нужны Rust с целевыми стандартными библиотеками, `clang` с целью wasm32 и Android NDK. В локальных проверках `+stable` означал `1.98.1`. Релиз MDK построен на `1.97.1`.

```bash
git clone --branch v0.22.0 --depth 1 https://github.com/marmot-protocol/mdk.git mdk-stage0
cd mdk-stage0
test "$(git rev-parse HEAD)" = 6ef5a3480b93e1f7ba7ab2f12b997b6ce535b91b
rustup target add --toolchain stable aarch64-apple-ios-sim aarch64-linux-android wasm32-unknown-unknown

cargo +stable build --locked --target aarch64-apple-ios-sim -p cgka-engine -p transport-nostr-peeler
ANDROID_NDK_HOME=/opt/homebrew/share/android-commandlinetools/ndk/29.0.14206865 \
    cargo +stable ndk -t arm64-v8a --platform 29 build --locked -p cgka-engine -p transport-nostr-peeler

CC_wasm32_unknown_unknown=clang cargo +stable build --locked --target wasm32-unknown-unknown \
    -p cgka-traits -p cgka-engine -p transport-nostr-peeler
```

Расширенный эксперимент проверяет нативный рантайм и хранилище на той же цели. Известный результат этой команды — ошибка `mio` при включённом Tokio `net`. Компиляция выделенных библиотек сама по себе не проверяет работу браузерного адаптера.

```bash
odin_dir="$(mktemp -d)"
bash scripts/install-odin.sh "$odin_dir"
CC_wasm32_unknown_unknown=clang ODIN="$odin_dir/odin" cargo +stable check --locked \
    --target wasm32-unknown-unknown -p marmot-app -p storage-sqlite
```

Отдельная проверка `storage-sqlite` тоже завершается ошибкой. `errno` не поддерживает target OS `unknown`.

```bash
CC_wasm32_unknown_unknown=clang cargo +stable check --locked --target wasm32-unknown-unknown -p storage-sqlite
```

## Transponder

Тесты запускают обработчик Marmot Push v1 на синтетических событиях, локальный relay и моки провайдеров. Токены реальных APNs и FCM не нужны. [Релиз](https://github.com/marmot-protocol/transponder/releases/tag/transponder-v0.2.1)

```bash
git clone --branch transponder-v0.2.1 --depth 1 https://github.com/marmot-protocol/transponder.git transponder-stage0
cd transponder-stage0
test "$(git rev-parse HEAD)" = 7be9649a9913c8f554ac52f9e6a3dc73ba5b643c
cargo +stable test --locked --no-run
cargo +stable test --locked --offline --lib crypto::
cargo +stable test --locked --offline --lib nostr::events::processor::
cargo +stable test --locked --offline --test sdk_notifications
cargo +stable test --locked --offline --lib push::apns::tests::test_mutable_alert_mode_builds_service_extension_payload
```

Проверка опциональной сборки gateway с Arti `0.47.0` на macOS. Команда не запускает Tor и не проверяет bootstrap, мосты или Snowflake.

```bash
cargo +stable check --locked --features tor
```
