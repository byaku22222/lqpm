"""End-to-end tests for the compiled CLI and indexer."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / 'target/debug'
sys.path.insert(0, str(ROOT / 'fixtures'))
from make_deb import build_deb, NATIVE, VERSION


class PackageTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, LQPM_HOME=str(self.root / 'store'), LQPM_OFFLINE='1')
        self.env.pop('LQPM_REGISTRY', None)
        self.deb = self.root / 'fixture.deb'
        self.deb.write_bytes(build_deb())
        self.digest = hashlib.sha256(self.deb.read_bytes()).hexdigest()
        self.manifest = self.root / 'lqpm.toml'
        self.manifest.write_text('[linuxqq]\nversion="3.2.35"\narch="amd64"\nprofile="native"\n')

    def cli(self, *args, fail=False, tool='lqpm'):
        result = subprocess.run([BIN / tool, *args], cwd=self.root, env=self.env,
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode == 0, not fail, (args, result.stdout, result.stderr))
        return (result.stderr if fail else result.stdout).strip()

    def test_cache_and_export(self):
        self.assertEqual(build_deb(), self.deb.read_bytes())
        self.assertIn(VERSION, self.cli('import', self.deb, '--offline'))
        self.cli('import', self.deb)
        self.assertEqual(len(json.loads(self.cli('list', '--local', '--json'))['builds']), 1)
        paths = {f['path'] for f in json.loads(self.cli('files', 'latest', '--json'))}
        self.assertEqual(paths, {'qq', 'resources/app/package.json', 'resources/app/data/notes.txt',
                                 *('resources/app/' + name for name in NATIVE)})
        out = self.root / 'metadata.json'
        self.cli('get', VERSION, 'resources/app/package.json', '-o', out)
        self.assertEqual(json.loads(out.read_text())['version'], VERSION)
        self.cli('get', VERSION, 'qq', '-o', out, fail=True)
        for bad in ['../qq', '/etc/passwd', 'resources/../qq', 'missing']:
            self.cli('get', VERSION, bad, '-o', 'bad', fail=True)
        self.assertFalse((self.root / 'bad').exists())
        full = Path(self.cli('install', VERSION))
        self.assertTrue(os.access(full / 'qq', os.X_OK))
        self.cli('verify', VERSION)

    def test_locked_install_and_tamper(self):
        self.cli('import', self.deb)
        self.cli('lock')
        lock = self.root / 'lqpm.lock'
        initial = lock.read_bytes()
        self.assertEqual(json.loads(initial)['build']['sha256'], self.digest)
        self.cli('sync', '--locked', '--offline')
        app = Path(self.cli('path', '--locked', '--app-dir'))
        self.assertTrue(app.is_absolute())
        self.assertEqual(app, Path(self.cli('path', '--locked')) / 'resources/app')
        self.assertEqual({str(f.relative_to(app)) for f in app.rglob('*') if f.is_file()}, set(NATIVE))
        self.assertEqual(str(app), self.cli('path', VERSION, '--profile', 'native', '--app-dir'))
        self.cli('sync', '--locked')
        self.cli('verify', '--locked')
        (app / 'wrapper.node').write_bytes(b'changed')
        self.cli('verify', '--locked', fail=True)
        self.cli('install', VERSION, '--profile', 'native', fail=True)
        self.manifest.write_text(self.manifest.read_text().replace('3.2.35', '3.2.36'))
        self.assertIn('differ', self.cli('sync', '--locked', fail=True))
        self.assertEqual(lock.read_bytes(), initial)

    def test_reissued_build(self):
        self.cli('import', self.deb)
        self.cli('lock')
        self.deb.write_bytes(build_deb(variant='reissued'))
        self.cli('import', self.deb)
        self.assertIn('AMBIGUOUS_BUILD', self.cli('files', VERSION, fail=True))
        self.assertIn(self.digest, self.cli('info', VERSION + '@' + self.digest[:12]))
        self.cli('sync', '--locked')
        self.cli('verify', '--locked')
        self.cli('update', fail=True)

    def test_bad_archives_never_reach_the_store(self):
        original = self.deb.read_bytes()
        damaged = bytearray(original)
        damaged[-50] ^= 0xff
        for data in [b'', b'not a deb', original[:-5], damaged,
                     build_deb(escape_entry=True), build_deb(duplicate_entry=True)]:
            self.deb.write_bytes(data)
            self.cli('import', self.deb, fail=True)
        self.assertEqual(self.cli('list', '--local'), '')
        self.assertFalse(list(self.root.rglob('lqpm-escape.txt')))
        self.deb.write_bytes(build_deb(evil_symlink=True))
        self.cli('import', self.deb)
        tree = Path(self.cli('install', VERSION))
        self.assertFalse(any(f.is_symlink() for f in tree.rglob('*')))

    def test_registry_round_trip(self):
        index = self.root / 'index.json'
        for _ in range(2):
            self.cli('add', self.deb, '--output', index, '--demo', tool='lqpm-indexer')
        self.cli('check', index, tool='lqpm-indexer')
        self.env['LQPM_REGISTRY'] = str(index)
        records = json.loads(self.cli('list', '--remote', '--json'))['builds']
        self.assertEqual(len(records), 1)
        self.assertTrue(records[0]['demo'])
        self.cli('lock')
        self.assertIn('OFFLINE_MISS', self.cli('sync', '--locked', fail=True))
        self.cli('import', self.deb)
        self.cli('sync', '--locked')
        plan = json.loads(self.cli('plan', VERSION, '--profile', 'native', '--json'))
        self.assertEqual((plan['download_bytes'], plan['files']), (0, 4))
        records[0]['files'][0]['path'] = '../escape'
        index.write_text(json.dumps({'schema': 1, 'builds': records}))
        self.cli('list', '--remote', fail=True)

    def test_transfer_limit_before_network(self):
        index = self.root / 'index.json'
        self.cli('add', self.deb, '--output', index, '--source-url',
                 'https://qqdl.gtimg.cn/fixture.deb', tool='lqpm-indexer')
        self.env.update(LQPM_REGISTRY=str(index), LQPM_OFFLINE='0')
        plan = json.loads(self.cli('plan', '--remote', VERSION, '--file', 'qq', '--json'))
        self.assertEqual(plan['download_bytes'], self.deb.stat().st_size)
        self.assertIn('DOWNLOAD_LIMIT', self.cli('get', VERSION, 'qq', '--max-download', '1B', fail=True))
        self.assertFalse((self.root / 'qq').exists())
        self.env['LQPM_REGISTRY'] = 'https://example.invalid/index.json'
        self.assertIn('OFFLINE_MISS', self.cli('list', '--remote', '--offline', fail=True))


if __name__ == '__main__':
    unittest.main(verbosity=2)
