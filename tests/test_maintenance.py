from datetime import date, timedelta
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from registry import maintain, notify


class Catalog(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name) / 'catalog'
        self.candidate = Path(tmp.name) / 'candidate'
        self.base.mkdir()
        self.candidate.mkdir()
        self.today = date(2026, 12, 30)
        self.first = self.package('3.2.35-1', 'a')
        self.second = self.package('3.2.36-2', 'b')
        self.write(self.base, [self.first])
        self.write(self.candidate, [self.first, self.second])

    @staticmethod
    def package(version, digest):
        return dict(version=version, arch='amd64', demo=False, sha256=digest*64,
                    profiles={'native': ['a']},
                    source_url='https://qqdl.gtimg.cn/qqfile/sample.deb')

    def write(self, root, builds):
        index = root / 'index.json'
        index.write_text(json.dumps({'schema': 1, 'builds': builds}))
        (root / 'audit.json').write_text(json.dumps({
            'date': self.today.isoformat(), 'index': maintain.digest(index),
            'package': builds[-1]['sha256'],
        }))

    def test_receipt_expires_and_detects_changed_index(self):
        receipt = self.base / 'audit.json'
        index = self.base / 'index.json'
        self.assertFalse(maintain.due(receipt, index, self.today + timedelta(days=27)))
        self.assertTrue(maintain.due(receipt, index, self.today + timedelta(days=28)))
        index.write_text('{}')
        self.assertTrue(maintain.due(receipt, index, self.today))

    def test_only_one_verified_package_can_change(self):
        maintain.validate_change(self.base, self.candidate)
        for builds in (
            [self.second],
            [dict(self.first, version='3.1.1-1'), self.second],
            [self.first, self.second, self.package('3.2.37-3', 'c')],
            [self.first, dict(self.second, demo=True)],
            [self.first, dict(self.second, version=self.first['version'])],
            [self.first, dict(self.second, source_url='https://other.example/qqfile/a.deb')],
        ):
            self.write(self.candidate, builds)
            with self.assertRaises(ValueError):
                maintain.validate_change(self.base, self.candidate)

    def test_artifact_cannot_change_after_verification(self):
        index = self.candidate / 'index.json'
        index.write_text(index.read_text() + ' ')
        with self.assertRaises(ValueError):
            maintain.validate_change(self.base, self.candidate)

    def test_no_change_skips_publish(self):
        with patch('registry.maintain.subprocess.check_output', return_value='') as run:
            unchanged = maintain.prepare(self.base, self.candidate, 'indexer', False, self.today)
            self.assertFalse(unchanged)
            self.assertNotIn('--refresh', run.call_args.args[0])
            with self.assertRaises(ValueError):
                maintain.prepare(self.base, self.candidate, 'indexer', True, self.today)
            self.assertIn('--refresh', run.call_args.args[0])


class Notifications(unittest.TestCase):
    def test_threshold(self):
        failures = [{'id': 2, 'conclusion': 'failure'}, {'id': 1, 'conclusion': 'timed_out'}]
        self.assertTrue(notify.persistent(failures, 3))
        self.assertFalse(notify.persistent(failures, 2))
        self.assertFalse(notify.persistent([{'id': 3, 'conclusion': 'success'}] + failures, 4))

    @patch('registry.notify.api')
    def test_only_manage_our_own_issue(self, api):
        owned = {'number': 9, 'user': {'login': 'github-actions[bot]'}, 'body': notify.MARKER}
        other = dict(owned, user={'login': 'user'}, number=1)
        api.return_value = [[other, owned]]
        notify.reconcile(True, 3, 'run')
        self.assertEqual(api.call_count, 1)
        notify.reconcile(False, 4, 'run')
        api.assert_called_with('issues/9', state='closed', state_reason='completed')

    @patch('registry.notify.api')
    def test_create_after_three_failures(self, api):
        api.side_effect = [[[]], {'workflow_runs': [
            {'id': 2, 'conclusion': 'failure'}, {'id': 1, 'conclusion': 'failure'},
        ]}, {}]
        notify.reconcile(True, 3, 'run')
        self.assertEqual(api.call_args.args, ('issues',))
        self.assertTrue(api.call_args.kwargs['body'].startswith(notify.MARKER))
