#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
. scripts/lib/common.sh
case "$1" in
  host)
    key=$(python3 - <<'PRESERVED_HOST'
import importlib.util, json, platform
from pathlib import Path
spec = importlib.util.spec_from_file_location('portable', 'scripts/ffmpeg/portable.py')
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
path = Path('scripts/ffmpeg/cache-provenance.json')
baseline = json.loads(path.read_text()).get('host/x86_64') if path.is_file() else None
if platform.system() == 'Linux' and baseline and m.recipes('host') == baseline['recipe_sha256']:
    print(baseline['build_identity'])
PRESERVED_HOST
)
    if [ -z "$key" ]; then key=$(bash scripts/ffmpeg/identity.sh host); fi
    ;;
  android)
    # Hosted images export their default NDK; select our pin explicitly.
    unset ANDROID_NDK_HOME ANDROID_NDK_ROOT
    resolve_android_ndk
    printf 'ANDROID_NDK_HOME=%s\nANDROID_NDK_ROOT=%s\n' "$ANDROID_NDK_HOME" "$ANDROID_NDK_HOME" >> "$GITHUB_ENV"
    key=$(bash scripts/ffmpeg/identity.sh android "$2")
    ;;
  ios)
    device=$(bash scripts/ffmpeg/identity.sh ios device)
    simulator=$(bash scripts/ffmpeg/identity.sh ios simulator)
    key="$device-$simulator"
    ;;
  *) exit 2 ;;
esac
printf 'key=%s\n' "$key" >> "$GITHUB_OUTPUT"
