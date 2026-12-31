"""End-to-end lifecycle tests for installed state, locks and recovery."""

from concurrent.futures import ThreadPoolExecutor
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


class LifecycleTests(unittest.TestCase):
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

    def cli(self, *args, fail=False, tool='lqpm', env=None):
        result = subprocess.run([BIN / tool, *args], cwd=self.root,
                                env=env or self.env, capture_output=True, text=True,
                                timeout=30)
        self.assertEqual(result.returncode == 0, not fail, (args, result.stdout, result.stderr))
        return (result.stderr if fail else result.stdout).strip()

    def test_selected_native_is_lightweight_and_resolves_after_newer_import(self):
        self.cli('import', self.deb)
        installed = json.loads(self.cli('install', VERSION, '--profile', 'native',
                                        '--retain', 'selected', '--json'))
        root = Path(installed['root'])
        app = Path(installed['app_dir'])
        self.assertEqual(installed['version'], VERSION)
        self.assertEqual(installed['sha256'], self.digest)
        self.assertEqual(installed['profile'], 'native')
        self.assertEqual(installed['source'], 'cache')
        self.assertFalse(installed['reused'])
        self.assertEqual(app, root / 'resources/app')
        self.assertEqual({f.name for f in app.iterdir() if f.is_file()},
                         {'libbugly.so', 'libcrbase.so', 'wrapper.node'})
        self.assertTrue((app / 'sharp-lib/libvips-cpp.so.42').is_file())
        self.assertFalse((app / 'package.json').exists())
        cache = self.root / 'store/packages' / self.digest
        self.assertTrue((cache / 'build.json').is_file())
        self.assertFalse((cache / 'tree').exists())
        self.assertFalse((cache / 'package.deb').exists())
        self.assertEqual(self.cli('path', VERSION, '--profile', 'native', '--app-dir'), str(app))
        self.cli('verify', VERSION, '--profile', 'native')

        self.deb.write_bytes(build_deb(NEWER))
        self.cli('import', self.deb)
        self.assertEqual(self.cli('path', VERSION, '--profile', 'native', '--app-dir'), str(app))
        self.cli('verify', VERSION, '--profile', 'native')

        selected = self.root / 'selected.so'
        self.cli('get', VERSION, 'resources/app/libbugly.so', '-o', selected)
        self.assertEqual(selected.read_bytes(), (app / 'libbugly.so').read_bytes())
        error = json.loads(self.cli('get', VERSION, 'resources/app/package.json',
                                    '-o', 'missing.json', '--json', fail=True))
        self.assertEqual(error['code'], 'OFFLINE_MISS')

        again = json.loads(self.cli('install', VERSION, '--profile', 'native', '--json'))
        self.assertTrue(again['reused'])
        self.assertEqual(again['source'], 'installed')

    def test_repair_quarantines_and_doctor_reports(self):
        self.cli('import', self.deb)
        app = Path(self.cli('install', VERSION, '--profile', 'native', '--retain', 'archive'))
        cache = self.root / 'store/packages' / self.digest
        self.assertFalse((cache / 'tree').exists())
        self.assertTrue((cache / 'package.deb').is_file())
        wrapper = app / 'resources/app/wrapper.node'
        original = wrapper.read_bytes()
        wrapper.write_bytes(b'changed')
        error = json.loads(self.cli('verify', VERSION, '--profile', 'native', '--json', fail=True))
        self.assertEqual(error['code'], 'INTEGRITY_MISMATCH')
        report = json.loads(self.cli('doctor', '--json'))
        row = next(r for r in report['installed'] if r['version'] == VERSION)
        self.assertFalse(row['ok'])
        self.assertIn('INTEGRITY_MISMATCH', row['message'])
        repaired = self.cli('repair', VERSION, '--profile', 'native', '--json')
        self.assertEqual(Path(json.loads(repaired)), app)
        self.assertEqual(wrapper.read_bytes(), original)
        self.cli('verify', VERSION, '--profile', 'native')
        self.assertTrue(any((self.root / 'store/corrupt').iterdir()))

    def test_install_restores_corrupt_cache_tree_from_retained_deb(self):
        self.cli('import', self.deb)
        tree = self.root / 'store/packages' / self.digest / 'tree'
        notes = tree / 'resources/app/data/notes.txt'
        original = notes.read_bytes()
        notes.write_bytes(b'X' * len(original))
        self.cli('install', VERSION, '--profile', 'full')
        self.assertEqual(notes.read_bytes(), original)
        self.cli('verify', VERSION, '--profile', 'full')

    def test_update_refuses_downgrade_and_reissue(self):
        self.cli('import', self.deb)
        self.cli('lock')
        lock = self.root / 'lqpm.lock'
        initial = lock.read_bytes()
        self.deb.write_bytes(build_deb(NEWER))
        self.cli('import', self.deb)
        outdated = json.loads(self.cli('outdated', '--json'))
        self.assertTrue(outdated['outdated'])
        self.assertEqual(outdated['available'], NEWER)
        preview = json.loads(self.cli('update', '--dry-run', '--json'))
        self.assertEqual(preview['version'], NEWER)
        self.assertEqual(lock.read_bytes(), initial)
        updated = json.loads(self.cli('update', '--json'))
        self.assertEqual(updated['version'], NEWER)

        old_store = self.root / 'old-store'
        env = dict(self.env, LQPM_HOME=str(old_store))
        old_deb = self.root / 'old.deb'
        old_deb.write_bytes(build_deb())
        self.cli('import', old_deb, env=env)
        error = self.cli('update', fail=True, env=env)
        self.assertIn('DOWNGRADE_REFUSED', error)
        self.assertEqual(json.loads(lock.read_bytes())['build']['version'], NEWER)
        self.assertEqual(json.loads(self.cli('update', '--allow-downgrade', '--json',
                                            env=env))['version'], VERSION)

        # Same version, different digest: refuse unless explicitly allowed.
        reissued = self.root / 'reissued.deb'
        reissued.write_bytes(build_deb(variant='reissued'))
        reissue_store = self.root / 'reissue-store'
        env = dict(self.env, LQPM_HOME=str(reissue_store))
        self.cli('import', reissued, env=env)
        error = self.cli('update', fail=True, env=env)
        self.assertIn('REISSUE_REFUSED', error)
        self.assertEqual(json.loads(self.cli('update', '--allow-downgrade', '--json',
                                            env=env))['sha256'],
                         hashlib.sha256(reissued.read_bytes()).hexdigest())

    def test_plan_accepts_multiple_files_and_reports_error_codes(self):
        self.cli('import', self.deb)
        plan = json.loads(self.cli('plan', VERSION, '--file', 'qq', '--file',
                                   'resources/app/package.json', '--json'))
        self.assertEqual(plan['selected'], ['qq', 'resources/app/package.json'])
        self.assertEqual(plan['files'], 2)
        self.assertEqual(plan['download_bytes'], 0)
        self.assertEqual(plan['source'], 'cache')
        self.assertGreater(plan['install_bytes'], 0)
        self.assertIn('cache_bytes', plan)
        self.assertIn('peak_bytes', plan)

        index = self.root / 'index.json'
        self.cli('add', self.deb, '--output', index, '--source-url',
                 'https://qqdl.gtimg.cn/fixture.deb', tool='lqpm-indexer')
        env = dict(self.env, LQPM_HOME=str(self.root / 'fresh'), LQPM_OFFLINE='0',
                   LQPM_REGISTRY=str(index))
        error = json.loads(self.cli('get', VERSION, 'qq', '--max-download', '1B',
                                    '--json', fail=True, env=env))
        self.assertEqual(error['code'], 'DOWNLOAD_LIMIT')
        self.assertFalse(error['retryable'])

    def test_uninstall_keeps_cache_and_reinstall_is_offline(self):
        self.cli('import', self.deb)
        root = self.cli('install', VERSION)
        self.cli('uninstall', VERSION, '--json')
        self.cli('path', VERSION, fail=True)
        cache = self.root / 'store/packages' / self.digest / 'tree'
        self.assertTrue(cache.is_dir())
        self.assertEqual(self.cli('install', VERSION), root)

    def test_concurrent_imports_and_installs_share_one_store(self):
        jobs = [('import', self.deb), ('install', VERSION, '--profile', 'native')]
        with ThreadPoolExecutor(max_workers=8) as pool:
            for args in jobs:
                results = list(pool.map(
                    lambda _: subprocess.run([BIN / 'lqpm', *args], cwd=self.root,
                                             env=self.env, capture_output=True, text=True,
                                             timeout=30),
                    range(8)))
                failures = [(r.returncode, r.stdout, r.stderr) for r in results if r.returncode]
                self.assertEqual(failures, [], args)
        self.cli('verify', VERSION, '--profile', 'native')

    def test_diff_reports_changed_files_and_profiles(self):
        self.cli('import', self.deb)
        self.deb.write_bytes(build_deb(NEWER))
        self.cli('import', self.deb)
        diff = json.loads(self.cli('diff', VERSION, NEWER, '--json'))
        self.assertEqual(diff['old'], VERSION)
        self.assertEqual(diff['new'], NEWER)
        self.assertGreater(len(diff['files']['modified']), 0)
        self.assertEqual(diff['files']['added'], [])
        self.assertEqual(diff['profiles']['native']['status'], 'unchanged')


if __name__ == '__main__':
    unittest.main(verbosity=2)
