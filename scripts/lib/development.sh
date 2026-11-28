#!/usr/bin/env bash
# Process-local defaults only; no global shell, Git or toolchain changes.
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
if [ "${CI:-}" != true ]; then
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
  export GRADLE_USER_HOME="${GRADLE_USER_HOME:-$root/.reference/gradle}"
  if [ -z "${JAVA_HOME:-}" ] || [ "${JAVA_HOME#*temurin-17}" != "$JAVA_HOME" ]; then
    for candidate in "$root"/.reference/local-tools/jdk-21*/Contents/Home; do
      if [ -x "$candidate/bin/java" ]; then export JAVA_HOME="$candidate"; break; fi
    done
  fi
  if [ -n "${JAVA_HOME:-}" ]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
  if [ -z "${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}" ] && [ -d /usr/local/share/android-commandlinetools/platforms ]; then
    export ANDROID_HOME=/usr/local/share/android-commandlinetools
  fi
fi
export RUSTUP_NO_UPDATE_CHECK=1
if [ -n "${ANDROID_HOME:-}" ]; then
  export ANDROID_SDK_ROOT="${ANDROID_SDK_ROOT:-$ANDROID_HOME}"
  export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.2.12479018}"
fi
