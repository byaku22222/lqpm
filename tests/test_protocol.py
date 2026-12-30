"""Exercise desktop hand-off without registering a handler on the host."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from fixtures.make_deb import VERSION, build_deb


CLI = Path(__file__).resolve().parents[1] / 'target/debug/lqpm'


class ProtocolTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.env = dict(HOME=str(self.home), PATH=str(self.home), LQPM_OFFLINE='1',
                        XDG_DATA_HOME=str(self.home / 'xdg'))
        self.downloads = self.home / 'Downloads'
        deb = build_deb()
        self.digest = hashlib.sha256(deb).hexdigest()
        (self.home / 'sample.deb').write_bytes(deb)
        self.uri = (f'lqpm://get?version={VERSION}&sha256={self.digest}'
                    '&file=qq&file=resources%2Fapp%2Fpackage.json')

    def cli(self, *args, **options):
        return subprocess.run([CLI, *args], env=self.env, cwd=self.home, timeout=10, **options)

    def interactive(self, answer):
        master, slave = os.openpty()
        try:
            os.write(master, answer + b'\n\n')
            return self.cli('open', '--', self.uri, stdin=slave, stderr=slave).returncode
        finally:
            os.close(master)
            os.close(slave)

    def test_user_registration(self):
        mime = self.home / 'xdg-mime'
        mime.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$HOME/args"\n')
        mime.chmod(0o700)
        self.cli('register-protocol', check=True, capture_output=True)
        args = (self.home / 'args').read_text().splitlines()
        self.assertEqual(args, ['default', 'lqpm-protocol.desktop', 'x-scheme-handler/lqpm'])
        entry = (self.home / 'xdg/applications' / args[1]).read_text().splitlines()
        self.assertIn('Terminal=true', entry)
        self.assertIn(f'Exec="{CLI}" open -- %u', entry)
        self.assertIn(f'MimeType={args[2]};', entry)

    def test_only_export_after_confirmation(self):
        result = self.cli('open', '--', self.uri, input=b'yes\n', capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b'TTY', result.stderr)
        self.assertNotEqual(self.interactive(b''), 0)
        self.assertFalse(self.downloads.exists())
        self.assertFalse((self.home / 'xdg').exists())
        self.cli('import', 'sample.deb', check=True, capture_output=True)
        self.assertEqual(self.interactive(b'yes'), 0)
        dest = self.downloads / f'lqpm-{VERSION}-{self.digest[:12]}'
        self.assertEqual((dest / 'qq').read_bytes(), b'LQPM fixture\n')
        metadata = json.loads((dest / 'resources/app/package.json').read_bytes())
        self.assertEqual(metadata['version'], VERSION)
        (dest / 'qq').write_text('keep')
        self.assertEqual(self.interactive(b'y'), 0)
        self.assertEqual((dest / 'qq').read_text(), 'keep')
        self.assertEqual((self.downloads / (dest.name + '-2') / 'qq').read_bytes(), b'LQPM fixture\n')
