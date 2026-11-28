#!/usr/bin/env python3
"""Focused artifact safety/relocation regressions; no native compilation."""
import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
import json
spec = importlib.util.spec_from_file_location('portable', Path(__file__).resolve().parents[1] / 'scripts/ffmpeg/portable.py')
portable = importlib.util.module_from_spec(spec)
spec.loader.exec_module(portable)

def archive(body):
    header = b'object.o/       ' + b'0           ' + b'0     ' + b'0     ' + b'100644  ' + str(len(body)).encode().ljust(10) + b'`\n'
    assert len(header) == 60
    return b'!<arch>\n' + header + body + (b'\n' if len(body) % 2 else b'')

class ArtifactTests(unittest.TestCase):
    def test_archive_truncation_and_wrong_architecture_reject(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'lib.a'
            body = bytearray(64); body[:6] = b'\x7fELF\x02\x01'
            struct.pack_into('<H',body,18,183)
            path.write_bytes(archive(body))
            portable.binary_check(path,'android','arm64-v8a')
            with self.assertRaises(ValueError): portable.binary_check(path,'android','x86_64')
            path.write_bytes(path.read_bytes()[:-1])
            with self.assertRaises(ValueError): list(portable.members(path))

    def test_apple_platform_and_minimum_are_not_host_architecture(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'lib.a'
            body = bytearray(56); body[:4] = b'\xcf\xfa\xed\xfe'
            struct.pack_into('<I',body,4,0x100000c)
            struct.pack_into('<I',body,16,1)
            struct.pack_into('<IIIIII',body,32,0x32,24,2,15 << 16,18 << 16,0)
            path.write_bytes(archive(body))
            portable.binary_check(path,'ios','device-arm64')
            with self.assertRaises(ValueError): portable.binary_check(path,'ios','sim-arm64')
            struct.pack_into('<I',body,44,16 << 16); path.write_bytes(archive(body))
            with self.assertRaises(ValueError): portable.binary_check(path,'ios','device-arm64')

    def test_host_recipe_compatibility_is_linux_scoped_and_exact(self):
        baseline=json.loads((portable.ROOT/'scripts/ffmpeg/cache-provenance.json').read_text())['host/x86_64']
        recipe='scripts/ffmpeg-builder/build-host.sh'
        with patch.object(portable.os,'uname',return_value=SimpleNamespace(sysname='Linux')):
            self.assertEqual(portable.recipes('host'),baseline['recipe_sha256'])
            actual_digest=portable.digest
            def changed(path):
                return 'f'*64 if str(path).endswith(recipe) else actual_digest(path)
            with patch.object(portable,'digest',side_effect=changed):
                self.assertEqual(portable.recipes('host')[recipe],'f'*64)
        with patch.object(portable.os,'uname',return_value=SimpleNamespace(sysname='Darwin')):
            self.assertEqual(portable.recipes('host')[recipe],portable.digest(portable.ROOT/recipe))

    def test_macos_host_rejects_other_platforms_and_newer_minimum(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(portable.os,'uname',return_value=SimpleNamespace(sysname='Darwin')), patch.object(portable.platform,'mac_ver',return_value=('14.8.9',(),'')):
            path = Path(temporary) / 'lib.a'
            body = bytearray(56); body[:4] = b'\xcf\xfa\xed\xfe'
            struct.pack_into('<I',body,4,0x1000007)
            struct.pack_into('<I',body,16,1)
            struct.pack_into('<IIIIII',body,32,0x32,24,1,14 << 16,15 << 16,0)
            path.write_bytes(archive(body))
            portable.binary_check(path,'host','x86_64')
            struct.pack_into('<I',body,40,7); path.write_bytes(archive(body))
            with self.assertRaises(ValueError): portable.binary_check(path,'host','x86_64')
            struct.pack_into('<II',body,40,1,15 << 16); path.write_bytes(archive(body))
            with self.assertRaises(ValueError): portable.binary_check(path,'host','x86_64')
            struct.pack_into('<IIII',body,32,0x24,16,14 << 16,15 << 16); path.write_bytes(archive(body))
            portable.binary_check(path,'host','x86_64')
            struct.pack_into('<I',body,32,0x25); path.write_bytes(archive(body))
            with self.assertRaises(ValueError): portable.binary_check(path,'host','x86_64')

    def test_relocation_rewrites_embedded_paths_and_preserves_original_bytes(self):
        original = b'prefix=/old/install\nexec_prefix=/old/install\nlibdir=/old/install/lib\nincludedir=/old/install/include/libpng16\nLibs: -L/old/install/lib -lpng16 -lz\n'
        with tempfile.TemporaryDirectory() as temporary:
            directory=Path(temporary); pc=directory/'lib/pkgconfig/libpng16.pc'; pc.parent.mkdir(parents=True); pc.write_bytes(original)
            portable.relocate(directory)
            self.assertNotIn(b'/old/install',pc.read_bytes())
            self.assertIn(b'-L${prefix}/lib',pc.read_bytes())
            self.assertEqual(pc.read_bytes(),portable.relocated_pc(original,directory))
            first=pc.read_bytes(); timestamp=pc.stat().st_mtime_ns
            portable.relocate(directory); self.assertEqual(first,pc.read_bytes())
            self.assertEqual(timestamp,pc.stat().st_mtime_ns, 'Unchanged package metadata must retain incremental timestamps')
            self.assertTrue((directory/'PKGCONFIG-ORIGINALS.json').is_file())

if __name__=='__main__': unittest.main()
