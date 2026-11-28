#!/usr/bin/env python3
"""Recover pinned compiled artifacts through authenticated, supported GitHub tools."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import re
import time

ROOT = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('target', choices=['android', 'ios', 'host'])
parser.add_argument('abi')
parser.add_argument('--recover', action='store_true', help='Export the exact existing cache without compilation')
args = parser.parse_args()
key = args.target + '/' + args.abi
if args.target == 'host': key = 'host/' + __import__('platform').system().lower() + '-' + args.abi
registry = json.loads((ROOT / 'scripts/ffmpeg/archives.json').read_text())
if key not in registry:
    raise SystemExit('No compatible downloadable archive recorded for ' + key + '. Export its existing exact cache first, or explicitly request reconstruction.')
record = registry[key]
if args.recover:
    selection = {'android/arm64-v8a': 'android-arm64', 'android/x86_64': 'android-x86_64',
                 'ios/device-arm64': 'ios-arm64', 'ios/sim-arm64': 'ios-arm64', 'host/linux-x86_64': 'linux-host'}.get(key)
    if selection is None: raise SystemExit('No compatible existing cache exporter for this host target')
    result = subprocess.check_output(['gh','workflow','run','export-native.yml','--repo','developerasaad/Velmux-Rebuilt',
                                      '--ref','main','-f','target=' + selection],text=True)
    match = re.search(r'/actions/runs/(\d+)', result)
    if not match: raise SystemExit('The export dispatch returned no run identity; inspect GitHub before retrying')
    run = int(match[1]); print('Recovering existing native cache, run', run, flush=True)
    deadline = time.monotonic() + 900
    while time.monotonic() < deadline:
        state = json.loads(subprocess.check_output(['gh','run','view',str(run),'--repo','developerasaad/Velmux-Rebuilt',
                                                    '--json','status,conclusion,workflowName'],text=True))
        if state['status'] == 'completed':
            if state['conclusion'] != 'success': raise SystemExit('Cache export failed; no reconstruction was started')
            break
        time.sleep(10)
    else: raise SystemExit('Cache export is still pending; retain its run identity and inspect it before another dispatch')
    record = dict(record, run=run)
cache = ROOT / '.reference/native-archives' / str(record['run']) / record['artifact']
archive = cache / record['archive']
if not archive.is_file():
    cache.mkdir(parents=True, exist_ok=True)
    print('Downloading existing compiled dependency archive:', key, flush=True)
    result = subprocess.run(['gh', 'run', 'download', str(record['run']), '--repo', 'developerasaad/Velmux-Rebuilt',
                             '--name', record['artifact'], '--dir', str(cache)])
    if result.returncode: raise SystemExit(75)  # Transfer/cache availability, not compatibility failure.
expected = archive.with_suffix('.gz.sha256').read_text().split()[0] if args.recover else record['sha256']
if hashlib.sha256(archive.read_bytes()).hexdigest() != expected:
    raise SystemExit('Artifact download checksum differs; preserved for investigation')
relative = {'device-arm64': 'ios/iphoneos', 'sim-arm64': 'ios/iphonesimulator'}.get(args.abi, args.target + '/' + args.abi)
if args.target == 'host': relative = 'host'
destination = ROOT / 'scripts/ffmpeg-builder/out' / relative
subprocess.run([sys.executable, str(ROOT / 'scripts/ffmpeg/portable.py'), 'install', args.target, args.abi,
                str(destination), '--archive', str(archive)], check=True)
