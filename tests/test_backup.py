from hashlib import sha256
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

from registry import backup


class ReleaseBackup(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.package = self.root / 'verified.deb'
        self.package.write_bytes(b'fixture package')
        self.digest = sha256(self.package.read_bytes()).hexdigest()
        self.build = dict(version='3.2.36-55723', arch='amd64', sha256=self.digest,
                          source_url='https://qqdl.gtimg.cn/qqfile/test.deb',
                          size=self.package.stat().st_size, demo=False)
        self.tag, self.filename = backup.names(self.build)
        self.index = self.root / 'index.json'
        self.index.write_text(json.dumps({'schema': 1, 'builds': [self.build]}))
        self.draft = dict(id=42, tag_name=self.tag, body=backup.MARKER, draft=True,
                          author={'login': 'github-actions[bot]'}, assets=[])
        self.asset = dict(name=self.filename, size=self.build['size'], state='uploaded',
                          digest=f'sha256:{self.digest}', browser_download_url='https://example.org')
        self.uploaded = dict(self.draft, assets=[self.asset])
        self.published = dict(self.uploaded, draft=False)

    def test_tag_and_source_constraints(self):
        self.assertEqual(self.filename, 'linuxqq_3.2.36-55723_amd64.deb')
        self.assertEqual(self.tag, f'linuxqq-3.2.36-55723-amd64-{self.digest[:12]}')
        for invalid in [dict(demo=True), dict(arch='arm64'), dict(version='../1'),
                        dict(size=2 << 30), dict(sha256='../file'),
                        dict(source_url='https://qqdl.gtimg.cn@other.invalid/qqfile/a.deb')]:
            with self.assertRaises(ValueError):
                backup.names(dict(self.build, **invalid))

    @patch.dict(os.environ, GITHUB_SHA='a' * 40)
    @patch('registry.backup.api')
    @patch('registry.backup.subprocess.run')
    def test_upload_then_publish_verified_draft(self, run, api):
        api.side_effect = [self.draft, self.uploaded, self.published]
        backup.publish(self.build, None, self.package, self.root)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(run.call_args.args[0][:4], ['gh', 'release', 'upload', self.tag])
        self.assertTrue(api.call_args_list[0].kwargs['payload']['draft'])
        self.assertEqual(api.call_args_list[1:], [
            call('/42'), call('/42', method='PATCH', payload={'draft': False, 'make_latest': 'false'})])

    @patch('registry.backup.api')
    @patch('registry.backup.subprocess.run')
    def test_reconcile_skips_published_and_resumes_verified_drafts(self, run, api):
        api.return_value = [[self.published]]
        backup.reconcile(self.index, self.root / 'absent')
        api.assert_called_once_with('?per_page=100', pages=True)
        api.reset_mock()
        api.return_value = self.published
        backup.publish(self.build, self.uploaded, None, self.root)
        api.assert_called_once_with('/42', method='PATCH', payload={'draft': False, 'make_latest': 'false'})
        run.assert_not_called()

    @patch('registry.backup.api')
    @patch('registry.backup.subprocess.run')
    def test_no_overwrite_or_unverified_publication(self, run, api):
        for invalid in [dict(body='unmanaged'), dict(author={'login': 'operator'}),
                        dict(assets=[dict(self.asset, digest='sha256:' + '0' * 64)]),
                        dict(assets=[dict(self.asset, size=1)]), dict(assets=[self.asset, self.asset])]:
            with self.assertRaises(ValueError):
                backup.publish(self.build, dict(self.published, **invalid), self.package, self.root)
        self.package.write_bytes(b'changed package')
        with self.assertRaises(ValueError):
            backup.publish(self.build, None, self.package, self.root)
        api.assert_not_called()
        run.assert_not_called()

    @patch('registry.backup.api')
    @patch('registry.backup.subprocess.run')
    def test_bad_upload_is_not_published(self, run, api):
        api.return_value = dict(self.uploaded, assets=[dict(self.asset, digest=None)])
        with self.assertRaises(ValueError):
            backup.publish(self.build, self.draft, self.package, self.root)
        api.assert_called_once_with('/42')

    @patch('registry.backup.subprocess.run')
    def test_history_recovery_requires_pinned_bytes(self, run):
        unavailable, success = Mock(returncode=22), Mock(returncode=0)
        run.side_effect = [unavailable, success]
        origin = backup.recover(self.build, self.package)
        self.assertTrue(origin.startswith('https://github.com/soloxiaoye2022/QQ-Linux/'))
        self.package.write_bytes(b'changed package')
        run.side_effect = [unavailable, success]
        with self.assertRaises(ValueError):
            backup.recover(self.build, self.package)

    @patch('registry.backup.mirror_by_digest')
    @patch('registry.backup.subprocess.run')
    def test_history_recovery_finds_mismatched_mirror_tag_by_digest(self, run, find):
        discovered = ('https://github.com/soloxiaoye2022/QQ-Linux/releases/download/'
                      '3.2.32-260812/QQ-3.2.32-260812-amd64.deb')
        find.return_value = discovered
        run.side_effect = [Mock(returncode=22), Mock(returncode=22), Mock(returncode=0)]
        self.assertEqual(backup.recover(self.build, self.package), discovered)
        self.assertEqual([c.args[0][-1] for c in run.call_args_list],
                         [self.build['source_url'], backup.mirror_url(self.build), discovered])
        find.assert_called_once_with(self.build)

    @patch('registry.backup.mirror_by_digest', return_value=None)
    @patch('registry.backup.subprocess.run')
    def test_history_recovery_fails_without_matching_mirror_asset(self, run, find):
        run.side_effect = [Mock(returncode=22), Mock(returncode=22)]
        with self.assertRaises(RuntimeError):
            backup.recover(self.build, self.package)
        find.assert_called_once_with(self.build)

    @patch('registry.backup.releases', return_value={})
    @patch('registry.backup.publish')
    def test_only_admitted_bytes_can_be_staged(self, publish, releases):
        self.package.write_bytes(b'unknown')
        with self.assertRaises(ValueError):
            backup.reconcile(self.index, self.package)
        publish.assert_not_called()

    @patch('registry.backup.releases', return_value={})
    @patch('registry.backup.publish')
    def test_new_build_first_and_failure_does_not_block_other_builds(self, publish, releases):
        old = dict(self.build, version='3.2.35-54395', sha256='a' * 64)
        self.index.write_text(json.dumps({'schema': 1, 'builds': [old, self.build]}))
        publish.side_effect = [RuntimeError('upload interrupted'), None]
        with self.assertRaises(RuntimeError):
            backup.reconcile(self.index, self.package)
        self.assertEqual([c.args[0] for c in publish.call_args_list], [self.build, old])
        self.assertEqual(publish.call_args_list[0].args[2], self.package)
        self.assertIsNone(publish.call_args_list[1].args[2])
