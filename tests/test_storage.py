"""End-to-end tests for storage management, registry snapshots, bundles and read-only use."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / 'target/debug'
sys.path.insert(0, str(ROOT / 'fixtures'))
from make_deb import build_deb, NATIVE, VERSION

NEWER = '3.2.35-55000'


class StorageTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.store = self.root / 'store'
        self.env = dict(os.environ, LQPM_HOME=str(self.store), LQPM_OFFLINE='1')
        self.env.pop('LQPM_REGISTRY', None)
        self.deb = self.root / 'fixture.deb'
        self.deb.write_bytes(build_deb())
        self.digest = hashlib.sha256(self.deb.read_bytes()).hexdigest()

    def cli(self, *args, fail=False, tool='lqpm', env=None, cwd=None):
        result = subprocess.run([BIN / tool, *args], cwd=cwd or self.root,
                                env=env or self.env, capture_output=True, text=True,
                                timeout=30)
        self.assertEqual(result.returncode == 0, not fail, (args, result.stdout, result.stderr))
        return (result.stderr if fail else result.stdout).strip()

    def test_store_stats_cache_clean_and_gc(self):
        self.cli('import', self.deb)
        self.cli('install', VERSION, '--profile', 'full')
        self.deb.write_bytes(build_deb(NEWER))
        newer_digest = hashlib.sha256(self.deb.read_bytes()).hexdigest()
        self.cli('import', self.deb)
        stats = json.loads(self.cli('store', 'stats', '--json'))
        self.assertEqual(stats['packages'], 2)
        self.assertEqual(stats['installed_builds'], 1)
        self.assertEqual(stats['installed_profiles'], 1)
        self.assertGreater(stats['cache_bytes'], 0)
        self.assertGreater(stats['install_bytes'], 0)
        self.assertGreater(stats['reclaimable_bytes'], 0)
        info = self.cli('store', 'info')
        self.assertIn('Packages: 2', info)

        entries = json.loads(self.cli('cache', 'list', '--json'))
        self.assertEqual(len(entries), 2)
        installed = next(e for e in entries if e['version'] == VERSION)
        cached = next(e for e in entries if e['version'] == NEWER)
        self.assertEqual(installed['installed_profiles'], 1)
        self.assertTrue(installed['tree'] and installed['deb'])
        self.assertEqual(cached['installed_profiles'], 0)

        preview = json.loads(self.cli('cache', 'clean', '--dry-run', '--json'))
        self.assertTrue(preview['dry_run'])
        self.assertGreater(preview['freed_bytes'], 0)
        self.assertTrue((self.store / 'packages' / self.digest / 'tree').is_dir())
        cleaned = json.loads(self.cli('cache', 'clean', '--json'))
        self.assertFalse(cleaned['dry_run'])
        self.assertGreaterEqual(cleaned['freed_bytes'], preview['freed_bytes'])
        old_cache = self.store / 'packages' / self.digest
        self.assertTrue((old_cache / 'build.json').is_file())
        self.assertFalse((old_cache / 'tree').exists())
        self.assertFalse((old_cache / 'package.deb').exists())
        self.assertFalse((self.store / 'packages' / newer_digest).exists())
        self.cli('verify', VERSION, '--profile', 'full')

        corrupt = self.store / 'corrupt' / 'junk'
        corrupt.mkdir(parents=True)
        (corrupt / 'data').write_bytes(b'junk')
        partial = self.store / 'partial' / 'abandoned.part'
        partial.parent.mkdir(parents=True)
        partial.write_bytes(b'abandoned')
        orphan = self.store / 'packages' / ('0' * 64)
        orphan.mkdir(parents=True)
        (orphan / 'build.json').write_text('not json')
        gc_preview = json.loads(self.cli('gc', '--dry-run', '--json'))
        self.assertTrue(gc_preview['dry_run'])
        kinds = {entry['kind'] for entry in gc_preview['entries']}
        self.assertEqual(kinds, {'corrupt', 'partial', 'orphan-package'})
        self.assertTrue(corrupt.exists() and partial.exists() and orphan.exists())
        gc = json.loads(self.cli('gc', '--json'))
        self.assertFalse(gc['dry_run'])
        self.assertFalse(corrupt.exists())
        self.assertFalse(partial.exists())
        self.assertFalse(orphan.exists())
        self.cli('verify', VERSION, '--profile', 'full')

    def test_registry_snapshot_offline_fallback_and_export_import(self):
        index = self.root / 'index.json'
        self.cli('add', self.deb, '--output', index, '--source-url',
                 'https://qqdl.gtimg.cn/fixture.deb', tool='lqpm-indexer')
        env = dict(self.env, LQPM_REGISTRY=str(index), LQPM_OFFLINE='0')
        refreshed = json.loads(self.cli('registry', 'refresh', '--json', env=env))
        self.assertEqual(len(refreshed['builds']), 1)
        status = json.loads(self.cli('registry', 'status', '--json', env=env))
        self.assertTrue(status['exists'])
        self.assertEqual(status['builds'], 1)
        self.assertIsNotNone(status['checked_at'])
        self.assertEqual(status['source'], str(index))

        offline = dict(self.env, LQPM_OFFLINE='1')
        offline.pop('LQPM_REGISTRY', None)
        listed = json.loads(self.cli('list', '--json', env=offline))
        self.assertEqual(len(listed['builds']), 1)
        files = json.loads(self.cli('files', 'latest', '--json', env=offline))
        self.assertTrue(any(f['path'] == 'resources/app/wrapper.node' for f in files))
        plan = json.loads(self.cli('plan', VERSION, '--profile', 'native', '--json', env=offline))
        self.assertEqual(plan['files'], 4)
        self.assertIn('OFFLINE_MISS', self.cli('registry', 'refresh', '--offline', fail=True))

        exported = self.root / 'exported.json'
        result = json.loads(self.cli('registry', 'export', exported, '--json', env=offline))
        self.assertEqual(result['builds'], 1)
        self.assertTrue(exported.is_file())
        self.cli('registry', 'export', exported, fail=True, env=offline)
        imported_store = self.root / 'imported'
        env2 = dict(self.env, LQPM_HOME=str(imported_store), LQPM_OFFLINE='1')
        env2.pop('LQPM_REGISTRY', None)
        result = json.loads(self.cli('registry', 'import', exported, '--json', env=env2))
        self.assertEqual(result['builds'], 1)
        listed = json.loads(self.cli('list', '--json', env=env2))
        self.assertEqual(len(listed['builds']), 1)

    def test_offline_bundle_create_verify_and_import(self):
        self.cli('import', self.deb)
        app = Path(self.cli('install', VERSION, '--profile', 'native', '--retain', 'selected'))
        self.assertEqual(app, Path(self.cli('path', VERSION, '--profile', 'native')))
        (self.root / 'lqpm.toml').write_text(
            '[linuxqq]\nversion="3.2.35"\narch="amd64"\nprofile="native"\n')
        self.cli('lock')
        bundle = self.root / 'native.lqpm'
        created = json.loads(self.cli('bundle', 'create', VERSION, '--profile', 'native',
                                      '-o', bundle, '--json'))
        self.assertEqual(created['files'], 4)
        self.assertTrue(bundle.is_file())
        verified = json.loads(self.cli('bundle', 'verify', bundle, '--json'))
        self.assertEqual(verified['profile'], 'native')
        self.assertEqual(verified['build']['version'], VERSION)
        self.assertEqual({f['path'] for f in verified['files']},
                         {'resources/app/' + name for name in NATIVE})
        second = self.root / 'again.lqpm'
        self.cli('bundle', 'create', VERSION, '--profile', 'native', '-o', second)
        self.assertEqual(bundle.read_bytes(), second.read_bytes())

        fresh = self.root / 'fresh'
        env = dict(self.env, LQPM_HOME=str(fresh))
        manifest = self.root / 'lqpm.toml'
        imported = json.loads(self.cli('bundle', 'import', bundle, '--locked', '--json',
                                       env=env, cwd=self.root))
        self.assertEqual(imported['version'], VERSION)
        self.assertEqual(imported['profile'], 'native')
        self.assertTrue((Path(imported['root']) / 'resources/app/wrapper.node').is_file())
        self.assertEqual(Path(self.cli('path', '--locked', '--app-dir', env=env)),
                         Path(imported['root']) / 'resources/app')
        self.cli('verify', '--locked', env=env)

        tampered = self.root / 'tampered.lqpm'
        data = bytearray(bundle.read_bytes())
        data[len(data) // 2] ^= 0xff
        tampered.write_bytes(data)
        self.cli('bundle', 'verify', tampered, fail=True)
        self.cli('bundle', 'import', tampered, '--locked', fail=True, env=env, cwd=self.root)

    def test_bundle_import_resolves_trusted_build_without_lock(self):
        self.cli('import', self.deb)
        self.cli('install', VERSION, '--profile', 'native')
        bundle = self.root / 'native.lqpm'
        self.cli('bundle', 'create', VERSION, '--profile', 'native', '-o', bundle)
        index = self.root / 'index.json'
        self.cli('add', self.deb, '--output', index, '--source-url',
                 'https://qqdl.gtimg.cn/fixture.deb', tool='lqpm-indexer')
        fresh = self.root / 'fresh'
        env = dict(self.env, LQPM_HOME=str(fresh), LQPM_REGISTRY=str(index))
        self.cli('registry', 'import', index, env=env)
        offline = dict(env, LQPM_OFFLINE='1')
        offline.pop('LQPM_REGISTRY', None)
        imported = json.loads(self.cli('bundle', 'import', bundle, '--json', env=offline))
        self.assertEqual(imported['version'], VERSION)
        self.assertTrue((Path(imported['root']) / 'resources/app/libbugly.so').is_file())
        self.cli('verify', VERSION, '--profile', 'native', env=offline)

    def test_read_only_mount_allows_reads_and_rejects_mutations(self):
        self.cli('import', self.deb)
        app = Path(self.cli('install', VERSION, '--profile', 'native', '--retain', 'selected'))
        mounted = self.root / 'mounted'
        shutil.copytree(self.store, mounted)
        env = dict(self.env, LQPM_HOME=str(mounted), LQPM_OFFLINE='1')
        env.pop('LQPM_REGISTRY', None)
        ro = ['--read-only']
        expected_root = mounted / app.relative_to(self.store)
        expected_app = expected_root / 'resources/app'
        self.assertEqual(Path(self.cli(*ro, 'path', VERSION, '--profile', 'native',
                                       '--app-dir', env=env)), expected_app)
        self.cli(*ro, 'verify', VERSION, '--profile', 'native', env=env)
        self.cli(*ro, 'doctor', '--json', env=env)
        self.cli(*ro, 'store', 'stats', '--json', env=env)
        self.assertEqual(len(json.loads(self.cli(*ro, 'list', '--local', '--json', env=env))['builds']), 1)
        out = self.root / 'from-mount.so'
        self.cli(*ro, 'get', VERSION, 'resources/app/libbugly.so', '-o', out, env=env)
        self.assertEqual(out.read_bytes(), (expected_app / 'libbugly.so').read_bytes())
        error = self.cli(*ro, 'get', VERSION, 'resources/app/package.json',
                         '-o', 'missing.json', '--json', fail=True, env=env)
        self.assertIn('READ_ONLY', error)
        for args in [
            ('install', VERSION, '--profile', 'native'),
            ('import', self.deb),
            ('uninstall', VERSION, '--profile', 'native'),
            ('cache', 'clean'),
            ('gc',),
            ('bundle', 'create', VERSION, '-o', 'x.lqpm'),
            ('registry', 'refresh'),
        ]:
            self.assertIn('READ_ONLY', self.cli(*ro, *args, fail=True, env=env))
        missing = dict(env, LQPM_HOME=str(self.root / 'absent'))
        self.assertIn('does not exist',
                      self.cli(*ro, 'path', VERSION, fail=True, env=missing))


if __name__ == '__main__':
    unittest.main(verbosity=2)
