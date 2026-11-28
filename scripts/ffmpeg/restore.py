#!/usr/bin/env python3
"""Recover pinned compiled artifacts through authenticated, supported GitHub tools."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('target', choices=['android', 'ios', 'host'])
parser.add_argument('abi')
args = parser.parse_args()
key = args.target + '/' + args.abi
registry = json.loads((ROOT / 'scripts/ffmpeg/archives.json').read_text())
if key not in registry:
    raise SystemExit('No compatible downloadable archive recorded for ' + key + '. Export its existing exact cache first, or explicitly request reconstruction.')
record = registry[key]
cache = ROOT / '.reference/native-archives' / str(record['run']) / record['artifact']
archive = cache / record['archive']
if not archive.is_file():
    cache.mkdir(parents=True, exist_ok=True)
    print('Downloading existing compiled dependency archive:', key, flush=True)
    subprocess.run(['gh', 'run', 'download', str(record['run']), '--repo', 'developerasaad/Velmux-Rebuilt',
                    '--name', record['artifact'], '--dir', str(cache)], check=True)
if hashlib.sha256(archive.read_bytes()).hexdigest() != record['sha256']:
    raise SystemExit('Pinned artifact download checksum differs; preserved for investigation')
relative = {'device-arm64': 'ios/iphoneos', 'sim-arm64': 'ios/iphonesimulator'}.get(args.abi, args.target + '/' + args.abi)
if args.target == 'host': relative = 'host'
destination = ROOT / 'scripts/ffmpeg-builder/out' / relative
subprocess.run([sys.executable, str(ROOT / 'scripts/ffmpeg/portable.py'), 'install', args.target, args.abi,
                str(destination), '--archive', str(archive)], check=True)
