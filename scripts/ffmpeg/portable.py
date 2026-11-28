#!/usr/bin/env python3
"""Package and validate target archives without confusing build provenance with compatibility."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import struct
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
LIBRARIES = 'avcodec avformat avutil avfilter swscale swresample x264 x265 mp3lame opus ogg vorbis vpx dav1d SvtAv1Enc freetype png16 harfbuzz fribidi ass zimg webp'.split()

def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def recipes(target):
    names = ['lib.sh', 'versions.json', 'validate.py', 'patch-aiff-layouts.py', 'build-' + target + '.sh']
    if target != 'host':
        names += ['manifest-from-config.py']
    if target == 'ios':
        names += ['package-ios-xcframework.sh']
    files = [ROOT / 'scripts/ffmpeg-builder' / name for name in names]
    files += [ROOT / 'scripts/lib/config.sh']
    if target == 'host':
        files += [ROOT / 'scripts/ffmpeg-builder/probe/velmux-ffmpeg-probe.c']
    return {str(p.relative_to(ROOT)): digest(p) for p in files}

def members(path):
    data = path.read_bytes()
    if data[:8] != b'!<arch>\n':
        raise ValueError('Not a regular static archive: ' + str(path))
    offset = 8
    while offset < len(data):
        header = data[offset:offset + 60]
        if len(header) != 60 or header[58:] != b'`\n':
            raise ValueError('Invalid archive member: ' + str(path))
        size = int(header[48:58])
        body = data[offset + 60:offset + 60 + size]
        if len(body) != size:
            raise ValueError('Truncated archive: ' + str(path))
        name = header[:16].strip()
        if name.startswith(b'#1/'):
            length = int(name[3:]); name, body = body[:length].rstrip(b'\0'), body[length:]
        if name not in (b'/', b'//', b'/SYM64/') and not name.startswith(b'__.SYMDEF'):
            yield body
        offset += 60 + size + size % 2

def binary_check(path, target, abi):
    count = 0
    for body in members(path):
        count += 1
        if target == 'android' or (target == 'host' and os.uname().sysname == 'Linux'):
            machine = {'arm64-v8a': 183, 'x86_64': 62}.get(abi, 62)
            if body[:4] == b'BC\xc0\xde':
                # Android SVT retains LLVM LTO members. Inspect their actual
                # target triple using a compatible LLVM reader, never host flags.
                candidates = [shutil.which('llvm-dis')]
                candidates += [str(p) for p in Path('/usr/lib').glob('llvm-*/bin/llvm-dis')]
                ndk = os.environ.get('ANDROID_NDK_HOME', '')
                if ndk:
                    candidates += [str(p) for p in Path(ndk).glob('toolchains/llvm/prebuilt/*/bin/llvm-dis')]
                tool = next((p for p in candidates if p and Path(p).is_file()), None)
                if not tool:
                    raise ValueError('LLVM bitcode validation requires llvm-dis (from the pinned NDK)')
                result = subprocess.run([tool, '-o', '-', '-'], input=body, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=30)
                triple = re.search(rb'target triple = "([^"]+)"', result.stdout)
                architecture = b'aarch64' if machine == 183 else b'x86_64'
                if result.returncode or not triple or not triple[1].startswith(architecture + b'-') or b'linux-android' not in triple[1]:
                    raise ValueError('Wrong LLVM target triple or unreadable LTO member: ' + str(path))
            elif body[:4] != b'\x7fELF' or len(body) < 20 or body[5] != 1 or struct.unpack_from('<H', body, 18)[0] != machine:
                raise ValueError('Wrong ELF architecture/format: ' + str(path))
        else:
            cpu = 0x1000007 if abi == 'x86_64' else 0x100000c
            if body[:4] != b'\xcf\xfa\xed\xfe' or len(body) < 32 or struct.unpack_from('<I', body, 4)[0] != cpu:
                raise ValueError('Wrong Mach-O architecture/format: ' + str(path))
            commands = struct.unpack_from('<I', body, 16)[0]; offset = 32
            for _ in range(commands):
                command, size = struct.unpack_from('<II', body, offset)
                if size < 8 or offset + size > len(body):
                    raise ValueError('Invalid Mach-O load command')
                if target == 'ios' and command == 0x32:
                    platform, minimum = struct.unpack_from('<II', body, offset + 8)
                    expected = 2 if abi == 'device-arm64' else 7
                    if platform != expected or minimum > (15 << 16):
                        raise ValueError('Wrong Apple platform/minimum OS: ' + str(path))
                offset += size
    if count == 0:
        raise ValueError('Empty static archive: ' + str(path))

def validate(directory, target, abi, check_recipes=True):
    record = json.loads((directory / 'PORTABLE.json').read_text())
    if record['schema'] != 1 or (record['target'], record['abi']) != (target, abi):
        raise ValueError('Portable target mismatch')
    if check_recipes and record['recipe_sha256'] != recipes(target):
        raise ValueError('Dependency construction recipes changed; this archive is incompatible')
    if target == 'host' and record['host'] != {'os': os.uname().sysname, 'arch': os.uname().machine}:
        raise ValueError('Host libraries are not portable between operating systems/architectures')
    if target == 'android' and (record['minimum_os'] != 29 or record['ndk'] != '27.2.12479018'):
        raise ValueError('Unsupported Android API/NDK contract')
    if target == 'ios' and record['minimum_os'] != '15.0':
        raise ValueError('Unsupported iOS minimum deployment')
    actual = {str(p.relative_to(directory)) for p in directory.rglob('*') if p.is_file() and p.name != 'PORTABLE.json'}
    if actual != set(record['files']):
        raise ValueError('Artifact file inventory changed')
    for name, expected in record['files'].items():
        path = directory / name
        if path.is_symlink() or not path.resolve().is_relative_to(directory.resolve()):
            raise ValueError('Artifact contains an unsafe path')
        # .pc prefixes are legitimate relocation; hash their canonical form.
        data = path.read_bytes()
        if name.endswith('.pc'):
            data = canonical_pc(data)
        if hashlib.sha256(data).hexdigest() != expected:
            raise ValueError('Artifact checksum mismatch: ' + name)
    required = ['lib/lib' + name + '.a' for name in LIBRARIES]
    required += ['include/libavcodec/avcodec.h', 'lib/pkgconfig/libavcodec.pc', 'share/velmux/ffmpeg-capabilities.json', 'BUILD-IDENTITY']
    for name in required:
        if not (directory / name).is_file():
            raise ValueError('Missing dependency closure file: ' + name)
    if (directory / 'BUILD-IDENTITY').read_text().splitlines()[0] != record['build_identity']:
        raise ValueError('Original build identity changed')
    for path in (directory / 'lib').glob('*.a'):
        binary_check(path, target, abi)
    return record

def canonical_pc(data):
    return b'\n'.join(b'prefix=@VELMUX_PREFIX@' if line.startswith(b'prefix=') else line for line in data.split(b'\n'))

def relocate(directory):
    for path in (directory / 'lib/pkgconfig').glob('*.pc'):
        lines = path.read_text().splitlines()
        path.write_text('\n'.join('prefix=' + str(directory.resolve()) if line.startswith('prefix=') else line for line in lines) + '\n')

def export(args):
    source = args.directory.resolve()
    identity = (source / 'BUILD-IDENTITY').read_text().splitlines()[0]
    if identity not in args.cache_key:
        raise ValueError('Restored cache key does not contain the original artifact identity')
    with tempfile.TemporaryDirectory() as temporary:
        directory = Path(temporary) / 'native'; directory.mkdir()
        for relative in ['include', 'lib/pkgconfig', 'share/velmux']:
            shutil.copytree(source / relative, directory / relative, symlinks=False)
        for path in (source / 'lib').glob('*.a'):
            shutil.copy2(path, directory / 'lib' / path.name)
        shutil.copy2(source / 'BUILD-IDENTITY', directory / 'BUILD-IDENTITY')
        files = {}
        for path in directory.rglob('*'):
            if path.is_file():
                data = canonical_pc(path.read_bytes()) if path.suffix == '.pc' else path.read_bytes()
                files[str(path.relative_to(directory))] = hashlib.sha256(data).hexdigest()
        record = dict(schema=1, target=args.target, abi=args.abi, build_identity=identity,
                      cache_key=args.cache_key, source_revision=subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip(),
                      host={'os': os.uname().sysname, 'arch': os.uname().machine},
                      minimum_os=29 if args.target == 'android' else '15.0' if args.target == 'ios' else None,
                      ndk='27.2.12479018' if args.target == 'android' else None,
                      recipe_sha256=recipes(args.target), files=files)
        if args.target == 'ios':
            record['xcode'] = subprocess.check_output(['xcodebuild', '-version'], text=True).strip()
            record['sdk'] = subprocess.check_output(['xcrun', '--sdk', 'iphoneos' if args.abi == 'device-arm64' else 'iphonesimulator', '--show-sdk-version'], text=True).strip()
        (directory / 'PORTABLE.json').write_text(json.dumps(record, indent=2, sort_keys=True) + '\n')
        validate(directory, args.target, args.abi)
        args.archive.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(args.archive, 'w:gz') as archive:
            archive.add(directory, arcname='native')
    args.archive.with_suffix(args.archive.suffix + '.sha256').write_text(digest(args.archive) + '  ' + args.archive.name + '\n')
    print('Exported validated compiled dependencies only:', args.archive)

def install(args):
    expected = args.archive.with_suffix(args.archive.suffix + '.sha256').read_text().split()[0]
    if digest(args.archive) != expected:
        raise ValueError('Download checksum mismatch')
    args.directory.parent.mkdir(parents=True, exist_ok=True)
    if args.directory.exists():
        raise ValueError('Destination exists; preserve it and choose an empty destination')
    with tempfile.TemporaryDirectory(dir=args.directory.parent) as temporary:
        with tarfile.open(args.archive) as archive:
            for member in archive.getmembers():
                if not (member.isfile() or member.isdir()) or member.name.startswith('/') or '..' in Path(member.name).parts:
                    raise ValueError('Unsafe archive member')
            archive.extractall(temporary)
        directory = Path(temporary) / 'native'
        validate(directory, args.target, args.abi)
        relocate(directory)
        validate(directory, args.target, args.abi)
        directory.rename(args.directory)
        relocate(args.directory)
    print('Installed compatible artifact; original provenance retained:', args.directory)

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('action', choices=['export', 'install', 'check'])
parser.add_argument('target', choices=['android', 'ios', 'host'])
parser.add_argument('abi')
parser.add_argument('directory', type=Path)
parser.add_argument('--archive', type=Path)
parser.add_argument('--cache-key')
if __name__ == '__main__':
    args = parser.parse_args()
    try:
        if args.action == 'export': export(args)
        elif args.action == 'install': install(args)
        else:
            validate(args.directory, args.target, args.abi)
            relocate(args.directory)
            print('Compatible local artifact verified:', args.directory)
    except (ValueError, OSError, KeyError, tarfile.TarError) as error:
        raise SystemExit('Native dependency rejected: ' + str(error))
