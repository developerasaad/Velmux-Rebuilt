#!/usr/bin/env bash
# Application consumption never silently constructs native dependencies.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
. scripts/lib/development.sh
mode=${1:?Expected host, android or ios}
shift
if [ "${1:-}" = --build ]; then
  shift
  echo '[velmux] Explicit native reconstruction requested.' >&2
  bash scripts/ffmpeg/fetch.sh "$mode" "$@"
  case "$mode" in
    host) selections="host:$(uname -m):host" ;;
    android) selections=''; for abi in "$@"; do selections="$selections android:$abi:android/$abi"; done ;;
    *) echo 'Apple reconstruction requires the dedicated target construction workflow.' >&2; exit 2 ;;
  esac
  for selection in $selections; do
    IFS=: read -r target abi relative <<< "$selection"
    directory="$root/scripts/ffmpeg-builder/out/$relative"
    identity=$(head -1 "$directory/BUILD-IDENTITY")
    archive="$root/.reference/native-built/$target-$abi-$identity.tar.gz"
    python3 scripts/ffmpeg/portable.py export "$target" "$abi" "$directory" --cache-key "$identity" --archive "$archive"
    preserved="$root/.reference/native-built/$target-$abi-$identity-prefix"
    [ ! -e "$preserved" ] || { echo 'Existing construction evidence is preserved; choose a different output.' >&2; exit 1; }
    mv "$directory" "$preserved"
    python3 scripts/ffmpeg/portable.py install "$target" "$abi" "$directory" --archive "$archive"
  done
  exit 0
fi
case "$mode" in
  host) selections="host:$(uname -m):host" ;;
  android) selections=''; for abi in "$@"; do selections="$selections android:$abi:android/$abi"; done ;;
  ios)
    case "${1:-}" in
      iphoneos) selections='ios:device-arm64:ios/iphoneos' ;;
      iphonesimulator) selections='ios:sim-arm64:ios/iphonesimulator' ;;
      *) echo 'Select iphoneos or iphonesimulator.' >&2; exit 2 ;;
    esac ;;
  *) exit 2 ;;
esac
[ -n "$selections" ] || { echo 'An Android ABI is required.' >&2; exit 2; }
for selection in $selections; do
  IFS=: read -r target abi relative <<< "$selection"
  directory="$root/scripts/ffmpeg-builder/out/$relative"
  if [ -f "$directory/PORTABLE.json" ]; then
    python3 scripts/ffmpeg/portable.py check "$target" "$abi" "$directory"
    continue
  fi
  if [ -n "${VELMUX_NATIVE_ARCHIVE_DIR:-}" ]; then
    archive="$VELMUX_NATIVE_ARCHIVE_DIR/$target-$abi.tar.gz"
    if [ -f "$archive" ]; then
      python3 scripts/ffmpeg/portable.py install "$target" "$abi" "$directory" --archive "$archive"
      continue
    fi
  fi
  if [ -f "$directory/BUILD-IDENTITY" ] && [ "${CI:-}" = true ]; then
    preserved_key=$(python3 - "$target" "$abi" "$directory" <<'PRESERVED_CACHE'
import importlib.util, json, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location('portable', 'scripts/ffmpeg/portable.py')
m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
baseline = json.load(open('scripts/ffmpeg/cache-provenance.json')).get(sys.argv[1] + '/' + sys.argv[2])
identity = (Path(sys.argv[3]) / 'BUILD-IDENTITY').read_text().splitlines()[0]
if baseline and (identity, m.recipes(sys.argv[1])) == (baseline['build_identity'], baseline['recipe_sha256']):
    print(baseline['cache_key'])
PRESERVED_CACHE
)
    if [ -n "$preserved_key" ]; then
      python3 scripts/ffmpeg/portable.py export "$target" "$abi" "$directory" --cache-key "$preserved_key" --archive "$root/build/native-portable/$target-$abi.tar.gz"
      echo '[velmux] Preserved compatible CI cache validated with original provenance.' >&2
      continue
    fi
    case "$target:$abi" in
      ios:device-arm64) expected=$(bash scripts/ffmpeg/identity.sh ios device) ;;
      ios:sim-arm64) expected=$(bash scripts/ffmpeg/identity.sh ios simulator) ;;
      android:*) expected=$(bash scripts/ffmpeg/identity.sh android "$abi") ;;
      host:*) expected=$(bash scripts/ffmpeg/identity.sh host) ;;
    esac
    if [ "$(head -1 "$directory/BUILD-IDENTITY")" = "$expected" ]; then
      python3 scripts/ffmpeg/portable.py export "$target" "$abi" "$directory" --cache-key "$expected" --archive "$root/build/native-portable/$target-$abi.tar.gz"
      echo '[velmux] Exact original CI cache validated; no construction.' >&2
      continue
    fi
  fi
  if [ ! -e "$directory" ] && python3 - "$target/$abi" <<'PYREGISTRY'
import json, sys
raise SystemExit(0 if sys.argv[1] in json.load(open('scripts/ffmpeg/archives.json')) else 1)
PYREGISTRY
  then
    if python3 scripts/ffmpeg/restore.py "$target" "$abi"; then
      :
    else
      status=$?
      [ "$status" = 75 ] || exit "$status"
      echo '[velmux] Download unavailable; recovering the existing exact cache without compilation.' >&2
      python3 scripts/ffmpeg/restore.py "$target" "$abi" --recover
    fi
    continue
  fi
  # Legacy CI caches keep their exact original identity and construction keys.
  # Only explicitly requested construction uses the former resolver fallback.
  echo "[velmux] No validated local $target/$abi artifact. Recover an existing archive with scripts/ffmpeg/restore.py; no dependency build was started." >&2
  echo "[velmux] For deliberate reconstruction: bash scripts/ffmpeg/resolve.sh $mode --build $*" >&2
  exit 1
done
