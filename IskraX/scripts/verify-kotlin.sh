#!/bin/bash
set -euo pipefail

if [[ $# != 4 ]]; then
    printf 'Usage: %s <java> <Gradle lib directory> <JNA jar> <SDK dylib or .so>\n' "$0" >&2
    exit 2
fi
java="$1"; gradle_libraries="$2"; jna="$3"; sdk="$4"
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
libs=("$gradle_libraries"/kotlin-stdlib-*.jar)
[[ ${#libs[@]} == 1 && -f "${libs[0]}" && -f "$jna" && -f "$sdk" ]]
fixture=$(mktemp -d "${TMPDIR:-/tmp}/iskra-x-kotlin.XXXXXX")
trap 'rm -f -- "$fixture/fixture.jar"; rmdir "$fixture"' EXIT
classpath="${libs[0]}:$jna"
"$java" -cp "$gradle_libraries/*" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler \
    -no-stdlib -no-reflect -jvm-target 17 -classpath "$classpath" \
    -d "$fixture/fixture.jar" "$root/bindings/kotlin/FixtureSession.kt" "$root/bindings/kotlin/FixtureSmoke.kt"
"$java" -cp "$fixture/fixture.jar:$classpath" wtf.iskra.x.foundation.FixtureSmokeKt "$sdk"
