#!/usr/bin/env bash
# Controlled app-owned verification on a personal, non-rooted device.
set -euo pipefail
cd "$(dirname "$0")/../.."
. scripts/lib/development.sh
if [ -z "${ANDROID_SERIAL:-}" ]; then
  devices=$(adb devices | awk 'NR>1 && $2=="device" {print $1}')
  count=$(printf '%s\n' "$devices" | awk 'NF {n++} END {print n+0}')
  [ "$count" = 1 ] || { echo 'Select one authorized device using ANDROID_SERIAL.' >&2; exit 1; }
  export ANDROID_SERIAL="$devices"
fi
api=$(adb shell getprop ro.build.version.sdk | tr -d '\r')
abis=$(adb shell getprop ro.product.cpu.abilist | tr -d '\r')
[ "$api" -ge 29 ] && [[ "$abis" == *arm64-v8a* ]] || { echo 'A supported API29+ arm64 device is required.' >&2; exit 1; }
export VELMUX_ANDROID_ABIS=arm64-v8a
bash scripts/ffmpeg/resolve.sh android arm64-v8a
[ -f build/media-fixtures/fixtures.json ] || bash scripts/ci/prepare-media-fixtures.sh
./gradlew -PbindingsTarget=android -PvelmuxAbis=arm64-v8a :android:assembleDebug :android:assembleDebugAndroidTest :android-fixtures:assembleDebug
# -r preserves existing data. Signature/version conflicts fail; never uninstall.
adb install -r -t tests/android-fixtures/build/outputs/apk/debug/android-fixtures-debug.apk
adb install -r -t android/build/outputs/apk/debug/android-debug.apk
adb install -r -t android/build/outputs/apk/androidTest/debug/android-debug-androidTest.apk
mkdir -p build/physical-android
# Deliberately bounded cases avoid emulator-only settings/font changes, launch
# resets and broad UI screenshots. Runtime outputs are retained locally only.
default_tests='com.velmux.mobile.ConversionIntegrationTest#videoAudioCopyPreservesNativeDecodedSamplesAndRetainsDiagnosticMedia,com.velmux.mobile.ConversionIntegrationTest#pickerVideoConversionPreservesDeviceSettingsAndUnrelatedJobs,com.velmux.mobile.ConversionIntegrationTest#nativeVideoCapabilitiesReportActualOsDeclarationsWithoutHardwareClaims,com.velmux.mobile.ConversionIntegrationTest#publicFacadeAudioEncodingIsImmutableIdempotentAndIndependentlyDecoded,com.velmux.mobile.ConversionIntegrationTest#videoRotationAndFlipBakeTheRequestedCornerPositionsIntoRealFrames,com.velmux.mobile.ConversionIntegrationTest#waveformUsesDecodedAllChannelSamplesWithoutCreatingJobsOrChangingTheSource,com.velmux.mobile.ConversionIntegrationTest#media3PreparesRendersAndSeeksTheRealProviderSource,com.velmux.mobile.ConversionIntegrationTest#audioReversalPreservesExactStereoSampleFramesAndImmutableIntent,com.velmux.mobile.ConversionIntegrationTest#aviH264CopyReframesRealPacketsWithoutEncodingOrChangingTheOriginal'
tests=${VELMUX_ANDROID_TESTS:-$default_tests}
capture_physical() {
  result=$?
  trap - EXIT
  pid=$(adb shell pidof com.velmux.mobile | tr -d '\r') || true
  if [ -n "$pid" ]; then adb logcat -d --pid="$pid" -v brief > build/physical-android/app-logcat.txt || true; fi
  adb exec-out run-as com.velmux.mobile.fixtures tar -C files -cf - evidence > build/physical-android/fixture-evidence.tar || true
  exit "$result"
}
trap capture_physical EXIT
adb shell input keyevent KEYCODE_WAKEUP
case "$tests" in
  *#media3*|*#picker*)
    deadline=$((SECONDS + 180))
    announced=false
    while adb shell 'dumpsys window policy | grep -m 1 "showing="' | grep -q 'showing=true'; do
      if [ "$announced" = false ]; then
        echo 'The UI test APKs are ready. Unlock the connected phone to continue; device settings are unchanged.'
        announced=true
      fi
      [ "$SECONDS" -lt "$deadline" ] || { echo 'Phone remained locked; UI verification was not accepted.' >&2; exit 1; }
      sleep 2
    done
    ;;
esac
adb shell am instrument -w -r -e class "$tests" com.velmux.mobile.test/androidx.test.runner.AndroidJUnitRunner > build/physical-android/instrumentation.txt
cat build/physical-android/instrumentation.txt
# Android's instrumentation command can return zero for failed or empty runs.
grep -Eq 'OK \([1-9][0-9]* tests?\)' build/physical-android/instrumentation.txt
if [ -z "${VELMUX_ANDROID_TESTS:-}" ]; then
  grep -Fq 'OK (9 tests)' build/physical-android/instrumentation.txt
  adb exec-out run-as com.velmux.mobile.fixtures tar -C files -cf - evidence > build/physical-android/fixture-evidence.tar
  python3 scripts/ci/verify-physical-outputs.py build/physical-android/fixture-evidence.tar "$api"
fi
python3 - "$api" <<'PY'
import json, subprocess, sys
from pathlib import Path
record = dict(source=subprocess.check_output(['git','rev-parse','HEAD'],text=True).strip(),
              tracked_changes=bool(subprocess.check_output(['git','diff','--name-only'],text=True).strip()),
              target='physical Android',api=int(sys.argv[1]),abi='arm64-v8a',
              limitations='Selected controlled instrumentation only; no device identifiers or personal media collected.')
Path('build/physical-android/verification.json').write_text(json.dumps(record,indent=2)+'\n')
PY
