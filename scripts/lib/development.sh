#!/usr/bin/env bash
# Process-local defaults only; no global shell, Git or toolchain changes.
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
if [ "${CI:-}" != true ]; then
  if [ -d "$root/scripts/ffmpeg-builder/out/host/share/aclocal" ]; then
    export ACLOCAL_PATH="$root/scripts/ffmpeg-builder/out/host/share/aclocal${ACLOCAL_PATH:+:$ACLOCAL_PATH}"
  fi
  for candidate in "$root"/.reference/local-tools/automake-*/bin; do
    if [ -x "$candidate/aclocal" ]; then export PATH="$candidate:$PATH"; break; fi
  done
  if [ -d "$root/.reference/media-inspection-tools/bin" ]; then
    export PATH="$root/.reference/media-inspection-tools/bin:$PATH"
  fi
  export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
  export GRADLE_USER_HOME="${GRADLE_USER_HOME:-$root/.reference/gradle}"
  java_major=0
  if [ -n "${JAVA_HOME:-}" ] && [ -x "$JAVA_HOME/bin/java" ]; then
    java_major=$("$JAVA_HOME/bin/java" -version 2>&1 | sed -n 's/.*version "\([0-9][0-9]*\).*/\1/p' | head -1)
  fi
  if [ "${java_major:-0}" -lt 21 ]; then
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
