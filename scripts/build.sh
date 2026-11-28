#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/lib/development.sh
bash scripts/check-build-environment.sh "${1:-}"
configuration=${VELMUX_BUILD_CONFIGURATION:-}
if [ -z "$configuration" ]; then
  if [ "${CI:-}" = true ]; then configuration=Release; else configuration=Debug; fi
fi
case "$configuration" in Debug) rust_profile=debug ;; Release) rust_profile=release ;; *) echo 'VELMUX_BUILD_CONFIGURATION must be Debug or Release.' >&2; exit 2 ;; esac
case "${1:-}" in
  host)
    bash scripts/ffmpeg/resolve.sh host
    if [ "$configuration" = Release ]; then
      cargo build --locked --manifest-path core/Cargo.toml --release
    else
      cargo build --locked --manifest-path core/Cargo.toml
    fi
    ;;
  android)
    . scripts/lib/common.sh
    resolve_android_ndk
    abis=${VELMUX_ANDROID_ABIS:-arm64-v8a}
    bash scripts/ffmpeg/resolve.sh android $abis
    ./gradlew -PbindingsTarget=android -PvelmuxAbis="${abis// /,}" :android:assemble"$configuration"
    if [ "$configuration" = Release ]; then apk=android/build/outputs/apk/release/android-release-unsigned.apk
    else apk=android/build/outputs/apk/debug/android-debug.apk; fi
    VELMUX_ANDROID_ABIS="$abis" VELMUX_RUST_PROFILE="$rust_profile" python3 scripts/ci/verify-apk.py "$apk"
    ;;
  ios-device|ios-simulator)
    if [ "$1" = ios-device ]; then
      sdk=iphoneos
    else
      sdk=iphonesimulator
    fi
    if [ "$sdk" = iphonesimulator ] && [ "$(uname -m)" != arm64 ]; then
      echo '[velmux] Cross compiling the recovered arm64 simulator target; it cannot run on this Intel host.' >&2
    fi
    bash scripts/ffmpeg/resolve.sh ios "$sdk"
    bash scripts/ci/apple-native-app.sh "$sdk" "$configuration"
    ;;
  *) echo 'Usage: scripts/build.sh host|android|ios-device|ios-simulator' >&2; exit 2 ;;
esac
