#!/usr/bin/env python3
"""Package and validate target archives without confusing build provenance with compatibility."""
import argparse
import base64
import hashlib
import json
import os
import platform
import re
from pathlib import Path
import shutil
import struct
import sys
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
    result = {str(p.relative_to(ROOT)): digest(p) for p in files}
    aliases_path = ROOT / 'scripts/ffmpeg/recipe-compatibility.json'
    if aliases_path.is_file():
        aliases = json.loads(aliases_path.read_text()).get(target + '/' + os.uname().sysname, {})
        for name, rule in aliases.items():
            if result.get(name) == rule['consumer_sha256']:
                result[name] = rule['producer_sha256']
    return result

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
    available_macos = 0
    if target == 'host' and os.uname().sysname == 'Darwin':
        version = tuple(int(part) for part in platform.mac_ver()[0].split('.'))
        available_macos = sum(part << shift for part, shift in zip(version, (16, 8, 0)))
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
                if (command == 0x32 and size < 24) or (command in (0x24, 0x25, 0x2f, 0x30) and size < 16):
                    raise ValueError('Truncated Mach-O platform command')
                if target == 'ios' and command == 0x32:
                    native_platform, minimum = struct.unpack_from('<II', body, offset + 8)
                    expected = 2 if abi == 'device-arm64' else 7
                    if native_platform != expected or minimum > (15 << 16):
                        raise ValueError('Wrong Apple platform/minimum OS: ' + str(path))
                if target == 'host' and command in (0x32, 0x24, 0x25, 0x2f, 0x30):
                    if command == 0x32:
                        native_platform, minimum = struct.unpack_from('<II', body, offset + 8)
                    else:
                        native_platform = 1 if command == 0x24 else 0
                        minimum = struct.unpack_from('<I', body, offset + 8)[0]
                    if native_platform != 1 or minimum > available_macos:
                        raise ValueError('Wrong macOS host platform/minimum OS: ' + str(path))
                offset += size
    if count == 0:
        raise ValueError('Empty static archive: ' + str(path))

def validate(directory, target, abi, check_recipes=True):
    record = json.loads((directory / 'PORTABLE.json').read_text())
    if record['schema'] != 1 or (record['target'], record['abi']) != (target, abi):
        raise ValueError('Portable target mismatch')
    if check_recipes and record['recipe_sha256'] != recipes(target):
        raise ValueError('Dependency construction recipes changed; this archive is incompatible')
    baseline_path = ROOT / 'scripts/ffmpeg/cache-provenance.json'
    baseline = json.loads(baseline_path.read_text()).get(target + '/' + abi) if baseline_path.is_file() else None
    known = baseline and (record['build_identity'], record['recipe_sha256']) == (baseline['build_identity'], baseline['recipe_sha256'])
    if not known:
        if record['host'] != {'os': os.uname().sysname, 'arch': os.uname().machine}:
            raise ValueError('No verified producer provenance exists for this foreign build')
        command = ['bash', str(ROOT / 'scripts/ffmpeg/identity.sh'), target]
        if target == 'android': command.append(abi)
        if target == 'ios': command.append('device' if abi == 'device-arm64' else 'simulator')
        if subprocess.check_output(command, text=True).strip() != record['build_identity']:
            raise ValueError('Unknown local artifact does not match its actual pinned construction identity')
    if target == 'host' and record['host'] != {'os': os.uname().sysname, 'arch': os.uname().machine}:
        raise ValueError('Host libraries are not portable between operating systems/architectures')
    if target == 'host' and os.uname().sysname == 'Linux':
        runtime = record.get('host_runtime') or (baseline or {}).get('host_runtime')
        if not runtime or runtime.get('libc') != subprocess.check_output(['getconf','GNU_LIBC_VERSION'], text=True).strip():
            raise ValueError('Linux host C runtime differs from the verified producer contract')
    if target == 'android' and (record['minimum_os'] != 29 or record['ndk'] != '27.2.12479018'):
        raise ValueError('Unsupported Android API/NDK contract')
    if target == 'ios' and record['minimum_os'] != '15.0':
        raise ValueError('Unsupported iOS minimum deployment')
    actual = {str(p.relative_to(directory)) for p in directory.rglob('*') if p.is_file() and p.name not in ('PORTABLE.json', 'PKGCONFIG-ORIGINALS.json')}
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
            originals_path = directory / 'PKGCONFIG-ORIGINALS.json'
            originals = json.loads(originals_path.read_text()) if originals_path.is_file() else {}
            original = base64.b64decode(originals.get(name, ''), validate=True)
            if not name.endswith('.pc') or hashlib.sha256(canonical_pc(original)).hexdigest() != expected or path.read_bytes() != relocated_pc(original, directory):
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
    subprocess.run([sys.executable, str(ROOT / 'scripts/ffmpeg-builder/validate.py'),
                    str(directory / 'share/velmux/ffmpeg-capabilities.json')], check=True,
                   stdout=subprocess.DEVNULL)
    return record

def canonical_pc(data):
    return b'\n'.join(b'prefix=@VELMUX_PREFIX@' if line.startswith(b'prefix=') else line for line in data.split(b'\n'))

def relocated_pc(data, directory):
    text = data.decode()
    roots = set()
    for line in text.splitlines():
        key, _, value = line.partition('=')
        if key in ('prefix', 'exec_prefix', 'libdir', 'includedir') and value.startswith('/'):
            if key == 'libdir' and value.endswith('/lib'): value = value[:-4]
            elif key == 'includedir' and '/include' in value: value = value.split('/include')[0]
            # Only the artifact's declared installation roots are relocated.
            roots.add(value)
    for root in sorted(roots, key=len, reverse=True):
        text = text.replace(root, '${prefix}')
    lines = ['prefix=' + str(directory.resolve()) if line.startswith('prefix=') else line for line in text.splitlines()]
    return ('\n'.join(lines) + '\n').encode()

def write_changed(path, data):
    if path.is_file() and path.read_bytes() == data:
        return
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as stream:
        temporary = Path(stream.name)
        stream.write(data)
    try:
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)

def relocate(directory):
    originals_path = directory / 'PKGCONFIG-ORIGINALS.json'
    originals = json.loads(originals_path.read_text()) if originals_path.is_file() else {}
    paths = list((directory / 'lib/pkgconfig').glob('*.pc'))
    for path in paths:
        relative = str(path.relative_to(directory))
        if relative not in originals: originals[relative] = base64.b64encode(path.read_bytes()).decode()
    # Publish original-byte proof before changing package paths, so concurrent
    # consumers never observe a rewritten file without its integrity evidence.
    write_changed(originals_path, (json.dumps(originals, indent=2, sort_keys=True) + '\n').encode())
    for path in paths:
        original = base64.b64decode(originals[str(path.relative_to(directory))], validate=True)
        write_changed(path, relocated_pc(original, directory))

def export(args):
    source = args.directory.resolve()
    identity = (source / 'BUILD-IDENTITY').read_text().splitlines()[0]
    if identity not in args.cache_key:
        raise ValueError('Restored cache key does not contain the original artifact identity')
    if args.cache_key.startswith('native-'):
        baseline = json.loads((ROOT / 'scripts/ffmpeg/cache-provenance.json').read_text()).get(args.target + '/' + args.abi)
        if not baseline or (baseline['cache_key'], baseline['build_identity'], baseline['recipe_sha256']) != (args.cache_key, identity, recipes(args.target)):
            raise ValueError('The original cache construction recipe/provenance does not match this export')
    else:
        command = ['bash', str(ROOT / 'scripts/ffmpeg/identity.sh'), args.target]
        if args.target == 'android': command.append(args.abi)
        if args.target == 'ios': command.append('device' if args.abi == 'device-arm64' else 'simulator')
        if subprocess.check_output(command, text=True).strip() != identity:
            raise ValueError('A newly constructed prefix must match its exact current build identity')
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
        if args.target == 'host' and os.uname().sysname == 'Linux':
            record['host_runtime'] = {'libc': subprocess.check_output(['getconf','GNU_LIBC_VERSION'], text=True).strip()}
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

if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['export', 'install', 'check'])
    parser.add_argument('target', choices=['android', 'ios', 'host'])
    parser.add_argument('abi')
    parser.add_argument('directory', type=Path)
    parser.add_argument('--archive', type=Path)
    parser.add_argument('--cache-key')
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
