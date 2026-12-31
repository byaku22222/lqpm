"""End-to-end tests for custom file selections and mirror handling."""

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
from make_deb import build_deb, VERSION

SELECTION = ('qq', 'resources/app/package.json')


class CustomSelectionTests(unittest.TestCase):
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

    def cli(self, *args, fail=False, env=None, cwd=None):
        result = subprocess.run([BIN / 'lqpm', *args], cwd=cwd or self.root,
                                env=env or self.env, capture_output=True, text=True,
                                timeout=30)
        self.assertEqual(result.returncode == 0, not fail, (args, result.stdout, result.stderr))
        return (result.stderr if fail else result.stdout).strip()

    def selection_args(self):
        args = []
        for path in SELECTION:
            args.extend(['--file', path])
        return args

    def test_custom_selection_lifecycle_and_selected_retention(self):
        self.cli('import', self.deb)
        args = self.selection_args()
        installed = json.loads(self.cli('install', VERSION, *args, '--json'))
        self.assertEqual(installed['profile'], 'custom')
        self.assertEqual(installed['files'], list(SELECTION))
        root = Path(installed['root'])
        self.assertTrue((root / 'qq').is_file())
        self.assertTrue((root / 'resources/app/package.json').is_file())
        self.assertFalse((root / 'wrapper.node').exists())
        self.assertFalse((root / 'resources/app/libbugly.so').exists())

        self.assertEqual(Path(self.cli('path', VERSION, *args)), root)
        self.assertEqual(Path(self.cli('path', VERSION, *args, '--app-dir')),
                         root / 'resources/app')
        verified = json.loads(self.cli('verify', VERSION, *args, '--json'))
        self.assertEqual(verified, {'version': VERSION, 'profile': 'custom', 'verified': True})
        doctor = json.loads(self.cli('doctor', '--json'))
        row = next(r for r in doctor['installed'] if r['profile'] == 'custom')
        self.assertTrue(row['ok'], row)
        self.assertEqual(Path(row['path']), root)

        entries = json.loads(self.cli('cache', 'list', '--json'))
        entry = next(e for e in entries if e['version'] == VERSION)
        self.assertEqual(entry['installed_profiles'], 1)
        self.assertFalse(entry['tree'])
        self.assertFalse(entry['deb'])

        removed = json.loads(self.cli('uninstall', VERSION, *args, '--json'))
        self.assertEqual(removed, {'version': VERSION, 'profile': 'custom',
                                   'removed': True, 'files': list(SELECTION)})
        self.assertFalse(root.exists())
        doctor = json.loads(self.cli('doctor', '--json'))
        self.assertEqual(doctor['installed'], [])

    def test_custom_selection_repairs_from_retained_cache(self):
        self.cli('import', self.deb)
        args = self.selection_args()
        installed = json.loads(self.cli('install', VERSION, *args, '--retain', 'full', '--json'))
        root = Path(installed['root'])
        expected = (root / 'resources/app/package.json').read_bytes()
        (root / 'qq').unlink()
        (root / 'resources/app/package.json').write_text('broken')
        self.cli('verify', VERSION, *args, fail=True)
        repaired = self.cli('repair', VERSION, *args)
        self.assertEqual(Path(repaired), root)
        self.assertEqual((root / 'resources/app/package.json').read_bytes(), expected)
        self.cli('verify', VERSION, *args)
        self.assertEqual((root / 'qq').read_bytes(), b'LQPM fixture\n')

    def test_custom_selection_validation(self):
        self.cli('import', self.deb)
        duplicate = ['--file', 'qq', '--file', 'qq']
        self.assertIn('duplicate', self.cli('install', VERSION, *duplicate, fail=True))
        self.assertIn('file not found', self.cli('install', VERSION, '--file', 'missing', fail=True))
        conflict = self.cli('install', VERSION, '--file', 'qq', '--profile', 'full', fail=True)
        self.assertIn('cannot be used with', conflict)
        self.cli('install', VERSION, '--profile', 'native')

    def test_mirror_requires_https_before_network(self):
        self.cli('import', self.deb)
        package = self.store / 'packages' / self.digest
        shutil.rmtree(package / 'tree')
        (package / 'package.deb').unlink()
        env = dict(self.env)
        env.pop('LQPM_OFFLINE', None)
        for mirror in ('http://example.invalid/mirror',
                       'https://example.invalid/mirror?token=1',
                       'https://example.invalid/mirror#fragment'):
            error = self.cli('install', VERSION, *self.selection_args(),
                             '--mirror', mirror, fail=True, env=env)
            self.assertTrue('HTTPS' in error or 'query or fragment' in error, error)
        self.cli('verify', VERSION, '--profile', 'native', fail=True)


if __name__ == '__main__':
    unittest.main(verbosity=2)
