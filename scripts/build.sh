#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/lib/development.sh
bash scripts/check-build-environment.sh "${1:-}"
case "${1:-}" in
  host)
    bash scripts/ffmpeg/resolve.sh host
    cargo build --locked --manifest-path core/Cargo.toml
    ;;
  android)
    . scripts/lib/common.sh
    resolve_android_ndk
    abis=${VELMUX_ANDROID_ABIS:-arm64-v8a}
    bash scripts/ffmpeg/resolve.sh android $abis
    ./gradlew -PbindingsTarget=android -PvelmuxAbis="${abis// /,}" :android:assembleRelease
    VELMUX_ANDROID_ABIS="$abis" python3 scripts/ci/verify-apk.py android/build/outputs/apk/release/android-release-unsigned.apk
    ;;
  ios-device|ios-simulator)
    if [ "$1" = ios-device ]; then
      sdk=iphoneos
    else
      sdk=iphonesimulator
    fi
    bash scripts/ffmpeg/resolve.sh ios "$sdk"
    bash scripts/ci/apple-native-app.sh "$sdk" Release
    ;;
  *) echo 'Usage: scripts/build.sh host|android|ios-device|ios-simulator' >&2; exit 2 ;;
esac
