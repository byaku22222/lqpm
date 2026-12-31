from hashlib import sha256
import bz2
import gzip
import io
import json
import lzma
import os
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from fixtures import make_deb
from registry import backup, native


NATIVE = ('libbugly.so', 'libcrbase.so', 'sharp-lib/libvips-cpp.so.42', 'wrapper.node')


def native_content(path, version, variant=''):
    return f'LQPM fixture: {path} {version} {variant}\n'.encode()


def records(version, variant='', executable=()):
    result = []
    for path in sorted(NATIVE):
        content = native_content(path, version, variant)
        result.append({
            'path': 'resources/app/' + path,
            'size': len(content),
            'sha256': sha256(content).hexdigest(),
            'executable': path in executable,
        })
    return result


def build_for(deb, version, file_records=None, **changes):
    data = Path(deb).read_bytes()
    build = {
        'version': version,
        'arch': 'amd64',
        'sha256': sha256(data).hexdigest(),
        'size': len(data),
        'source_url': 'https://qqdl.gtimg.cn/qqfile/test.deb',
        'demo': False,
        'files': records(version) if file_records is None else file_records,
        'profiles': {
            'native': ['resources/app/' + path for path in sorted(NATIVE)],
        },
    }
    build.update(changes)
    return build


def tar_bytes(entries):
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode='w', format=tarfile.GNU_FORMAT) as archive:
        for name, content, mode in entries:
            info = tarfile.TarInfo(name)
            if isinstance(content, str):
                info.type = tarfile.SYMTYPE
                info.linkname = content
                info.mode = mode
                archive.addfile(info)
            else:
                info.mode = mode
                info.size = len(content)
                archive.addfile(info, io.BytesIO(content))
    return output.getvalue()


def custom_deb(version, entries, data_name='data.tar.xz', payload=None):
    control = (f'Package: linuxqq-fixture\nVersion: {version}\nArchitecture: amd64\n'
               'Maintainer: LQPM <test@example.invalid>\nDescription: Synthetic test files\n')
    control_tar = make_deb.tar([('./control', control.encode())])
    data = tar_bytes(entries) if payload is None else payload
    if payload is None:
        if data_name == 'data.tar':
            pass
        elif data_name == 'data.tar.xz':
            data = lzma.compress(data, preset=1)
        elif data_name == 'data.tar.gz':
            data = gzip.compress(data, mtime=0)
        elif data_name == 'data.tar.bz2':
            data = bz2.compress(data)
        elif data_name == 'data.tar.zst':
            from compression import zstd
            data = zstd.compress(data)
        else:
            data = data
    return b''.join((
        b'!<arch>\n',
        make_deb.member('debian-binary', b'2.0\n'),
        make_deb.member('control.tar.gz', gzip.compress(control_tar, mtime=0)),
        make_deb.member(data_name, data),
    ))


def entries(version, variant='', executable=(), omit=(), symlinks=(), extra=()):
    result = [
        ('./opt/QQ/resources/app/package.json', b'{}', 0o644),
        ('./opt/QQ/resources/app/sharp-lib/libvips-cpp.so', 'libvips-cpp.so.42', 0o777),
    ]
    for path in sorted(NATIVE):
        if path in omit:
            continue
        if path in symlinks:
            result.append(('./opt/QQ/resources/app/' + path, symlinks[path], 0o777))
        else:
            result.append((
                './opt/QQ/resources/app/' + path,
                native_content(path, version, variant),
                0o755 if path in executable else 0o644,
            ))
    result.extend(extra)
    return result


class NativeBundle(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.version = make_deb.VERSION
        self.deb = self.root / 'fixture.deb'
        self.deb.write_bytes(make_deb.build_deb(self.version))
        self.build = build_for(self.deb, self.version)

    def test_asset_names_and_fixed_urls(self):
        bundle, manifest = native.names(self.build)
        self.assertEqual(bundle, f'linuxqq_{self.version}_amd64_native.tar.xz')
        self.assertEqual(manifest, f'linuxqq_{self.version}_amd64_native.json')
        urls = native.urls(self.build)
        self.assertEqual(urls['tag'], backup.names(self.build)[0])
        self.assertEqual(
            urls['bundle'],
            f'https://github.com/{backup.REPO}/releases/download/{urls["tag"]}/{bundle}')
        self.assertEqual(
            urls['manifest'],
            f'https://github.com/{backup.REPO}/releases/download/{urls["tag"]}/{manifest}')
        self.assertEqual(
            urls['deb'],
            f'https://github.com/{backup.REPO}/releases/download/{urls["tag"]}/'
            f'linuxqq_{self.version}_amd64.deb')
        for invalid in [dict(demo=True), dict(arch='arm64'), dict(version='../1'),
                        dict(size=2 << 30), dict(sha256='../file')]:
            with self.assertRaises(ValueError):
                native.names(dict(self.build, **invalid))

    def test_manifest_only_accepts_the_trusted_native_profile(self):
        self.assertEqual(
            [record['path'] for record in native.manifest(self.build)],
            sorted(NATIVE))
        without_profiles = build_for(self.deb, self.version)
        without_profiles.pop('profiles')
        self.assertEqual(native.manifest(without_profiles), native.manifest(self.build))
        missing = build_for(self.deb, self.version, records(self.version)[:-1])
        with self.assertRaises(ValueError):
            native.manifest(missing)
        short = build_for(self.deb, self.version, profiles={
            'native': ['resources/app/libbugly.so'],
        })
        with self.assertRaises(ValueError):
            native.manifest(short)
        duplicate = build_for(
            self.deb, self.version, self.records_with_duplicate_path())
        with self.assertRaises(ValueError):
            native.manifest(duplicate)

    @staticmethod
    def records_with_duplicate_path():
        result = records(make_deb.VERSION)
        result.append(dict(result[0]))
        return result

    def test_bundle_and_manifest_are_deterministic(self):
        first = native.create(self.build, self.deb, self.root / 'first')
        second = native.create(self.build, self.deb, self.root / 'second')
        bundle_name, manifest_name = native.names(self.build)
        first_bundle = (self.root / 'first' / bundle_name).read_bytes()
        second_bundle = (self.root / 'second' / bundle_name).read_bytes()
        self.assertEqual(first_bundle, second_bundle)
        self.assertEqual(
            (self.root / 'first' / manifest_name).read_bytes(),
            (self.root / 'second' / manifest_name).read_bytes())
        self.assertEqual(first['bundle']['size'], len(first_bundle))
        self.assertEqual(first['bundle']['sha256'], sha256(first_bundle).hexdigest())
        self.assertEqual(first_bundle[:6], b'\xfd7zXZ\x00')
        self.assertEqual(first_bundle[7], 4)  # CRC64 check id
        with tarfile.open(fileobj=io.BytesIO(first_bundle), mode='r:xz') as archive:
            members = archive.getmembers()
            self.assertEqual([member.name for member in members], sorted(NATIVE))
            for member in members:
                self.assertTrue(member.isfile())
                self.assertEqual(member.mode, 0o644)
                self.assertEqual(member.mtime, 0)
                self.assertEqual((member.uid, member.gid), (0, 0))
                self.assertEqual((member.uname, member.gname), ('', ''))
                self.assertFalse(member.issym() or member.islnk() or member.isdir())
        payload = json.loads((self.root / 'first' / manifest_name).read_text())
        self.assertEqual(set(payload), {
            'schema', 'version', 'arch', 'deb_sha256', 'bundle', 'files'})
        self.assertEqual(payload['schema'], 1)
        self.assertEqual(payload['version'], self.version)
        self.assertEqual(payload['arch'], 'amd64')
        self.assertEqual(payload['deb_sha256'], self.build['sha256'])
        self.assertEqual(payload['bundle'], {
            'name': bundle_name,
            'size': first['bundle']['size'],
            'sha256': first['bundle']['sha256'],
        })
        self.assertEqual(
            [record['path'] for record in payload['files']], sorted(NATIVE))
        self.assertEqual(native.verify_manifest(self.build, payload), payload['bundle'])
        self.assertNotIn('timestamp', json.dumps(payload))

    def test_manifest_verification_rejects_tampering(self):
        info = native.create(self.build, self.deb, self.root / 'verify')
        raw = (self.root / 'verify' / info['manifest']['name']).read_bytes()
        payload = json.loads(raw)
        self.assertEqual(
            native.verify_manifest(self.build, payload, raw), payload['bundle'])
        mutations = (
            lambda data: data['files'][0].update(sha256='0' * 64),
            lambda data: data['bundle'].update(name='other.tar.xz'),
            lambda data: data.update(version='1.2.3-4'),
            lambda data: data.update(schema=2),
            lambda data: data.update(extra='value'),
        )
        for mutate in mutations:
            bad = json.loads(raw)
            mutate(bad)
            with self.assertRaises(ValueError):
                native.verify_manifest(self.build, bad)
        with self.assertRaises(ValueError):
            native.verify_manifest(self.build, payload, raw + b'\n')

    def test_executable_mode_follows_catalog(self):
        deb = self.root / 'executable.deb'
        deb.write_bytes(custom_deb(
            self.version,
            entries(self.version, executable=('wrapper.node',))))
        build = build_for(deb, self.version, records(self.version, executable=('wrapper.node',)))
        info = native.create(build, deb, self.root / 'executable')
        with tarfile.open(
                fileobj=io.BytesIO((self.root / 'executable' / info['bundle']['name']).read_bytes()),
                mode='r:xz') as archive:
            modes = {member.name: member.mode for member in archive.getmembers()}
        self.assertEqual(modes['wrapper.node'], 0o755)
        self.assertEqual(modes['libbugly.so'], 0o644)

    def test_rejects_catalog_and_payload_mismatches(self):
        bad_size = records(self.version)
        bad_size[0] = dict(bad_size[0], size=bad_size[0]['size'] + 1)
        with self.assertRaises(ValueError):
            native.create(build_for(self.deb, self.version, bad_size), self.deb, self.root / 'size')
        bad_digest = records(self.version)
        bad_digest[0] = dict(bad_digest[0], sha256='0' * 64)
        with self.assertRaises(ValueError):
            native.create(build_for(self.deb, self.version, bad_digest), self.deb, self.root / 'digest')
        with self.assertRaises(ValueError):
            native.create(
                build_for(self.deb, self.version, records(self.version, executable=('wrapper.node',))),
                self.deb, self.root / 'mode')
        with self.assertRaises(ValueError):
            native.create(dict(self.build, sha256='0' * 64), self.deb, self.root / 'deb')

    def test_rejects_missing_native_file(self):
        deb = self.root / 'missing.deb'
        deb.write_bytes(custom_deb(self.version, entries(self.version, omit=('wrapper.node',))))
        with self.assertRaises(ValueError):
            native.create(build_for(deb, self.version), deb, self.root / 'missing')

    def test_rejects_traversal_duplicates_and_links(self):
        for variant, extra in (
                ('escape', dict(escape_entry=True)),
                ('duplicate', dict(duplicate_entry=True)),
                ('symlink', dict(evil_symlink=True))):
            deb = self.root / f'{variant}.deb'
            deb.write_bytes(make_deb.build_deb(self.version, **extra))
            with self.assertRaises(ValueError, msg=variant):
                native.create(build_for(deb, self.version), deb, self.root / variant)
        native_link = self.root / 'native-link.deb'
        native_link.write_bytes(custom_deb(
            self.version,
            entries(self.version, symlinks={'wrapper.node': '/etc/passwd'})))
        with self.assertRaises(ValueError):
            native.create(build_for(native_link, self.version), native_link, self.root / 'native-link')

    def test_supported_data_compressions(self):
        for data_name in ('data.tar', 'data.tar.gz', 'data.tar.bz2'):
            deb = self.root / (data_name + '.deb')
            deb.write_bytes(custom_deb(self.version, entries(self.version), data_name))
            info = native.create(
                build_for(deb, self.version), deb,
                self.root / ('out-' + data_name.replace('.', '-')))
            self.assertTrue((self.root / ('out-' + data_name.replace('.', '-')) /
                             info['bundle']['name']).is_file())
        try:
            from compression import zstd  # noqa: F401
        except ImportError:
            return
        deb = self.root / 'zst.deb'
        deb.write_bytes(custom_deb(self.version, entries(self.version), 'data.tar.zst'))
        info = native.create(build_for(deb, self.version), deb, self.root / 'zst')
        self.assertTrue((self.root / 'zst' / info['bundle']['name']).is_file())

    def test_unsupported_compression_is_clear(self):
        deb = self.root / 'unsupported.deb'
        deb.write_bytes(custom_deb(
            self.version, entries(self.version), 'data.tar.lz',
            payload=tar_bytes(entries(self.version))))
        with self.assertRaisesRegex(ValueError, 'unsupported'):
            native.create(build_for(deb, self.version), deb, self.root / 'unsupported')


class NativeReleaseBackup(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.version = make_deb.VERSION
        self.candidate = self.root / 'verified.deb'
        self.candidate.write_bytes(make_deb.build_deb(self.version))
        self.build = build_for(self.candidate, self.version)
        self.tag, self.deb_name = backup.names(self.build)
        self.bundle_name, self.manifest_name = native.names(self.build)
        self.info = native.create(self.build, self.candidate, self.root / 'assets')
        self.deb_asset = self.asset(self.deb_name, self.build['size'], self.build['sha256'])
        self.bundle_asset = self.asset(
            self.bundle_name, self.info['bundle']['size'], self.info['bundle']['sha256'])
        self.manifest_asset = self.asset(
            self.manifest_name, self.info['manifest']['size'], self.info['manifest']['sha256'])

    def asset(self, name, size, digest):
        return {
            'name': name,
            'size': size,
            'state': 'uploaded',
            'digest': 'sha256:' + digest,
            'browser_download_url':
                f'https://github.com/{backup.REPO}/releases/download/{self.tag}/{name}',
        }

    def release(self, assets, draft=False):
        return {
            'id': 42,
            'tag_name': self.tag,
            'body': backup.MARKER,
            'draft': draft,
            'author': {'login': 'github-actions[bot]'},
            'assets': list(assets),
        }

    def complete(self, draft=False):
        return self.release(
            [self.deb_asset, self.bundle_asset, self.manifest_asset], draft=draft)

    def test_complete_release_is_skipped_without_network(self):
        release = self.complete()
        self.assertTrue(backup.verified_asset(release, self.build))
        with patch('registry.backup.api') as api, patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, release, None, self.root / 'work')
        api.assert_not_called()
        run.assert_not_called()

    def test_complete_release_with_candidate_reuses_it_without_upload(self):
        with patch('registry.backup.api') as api, patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, self.complete(), self.candidate, self.root / 'work')
        api.assert_not_called()
        run.assert_not_called()

    def test_native_assets_are_not_conflicts_for_legacy_entries(self):
        legacy = build_for(self.candidate, self.version)
        legacy.pop('files')
        legacy.pop('profiles')
        release = self.complete()
        self.assertTrue(backup.verified_asset(release, legacy))
        with patch('registry.backup.api') as api, patch('registry.backup.subprocess.run') as run:
            backup.publish(legacy, release, None, self.root / 'legacy')
        api.assert_not_called()
        run.assert_not_called()

    def test_complete_draft_is_published_after_verification(self):
        published = self.complete()
        with patch('registry.backup.api', return_value=published) as api, \
                patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, self.complete(draft=True), None, self.root / 'work')
        api.assert_called_once_with(
            '/42', method='PATCH', payload={'draft': False, 'make_latest': 'false'})
        run.assert_not_called()

    def test_missing_native_is_supplemented_on_published_release(self):
        release = self.release([self.deb_asset])
        with patch('registry.backup.api', return_value=self.complete()) as api, \
                patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, release, self.candidate, self.root / 'work')
        self.assertEqual(run.call_count, 1)
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ['gh', 'release', 'upload', self.tag])
        self.assertEqual(set(command[4:-2]), {
            str(self.root / 'work' / self.bundle_name),
            str(self.root / 'work' / self.manifest_name),
        })
        self.assertEqual(command[-2:], ['--repo', backup.REPO])
        api.assert_called_once_with('/42')

    def test_missing_native_on_draft_is_uploaded_before_publishing(self):
        draft = self.release([self.deb_asset], draft=True)
        uploaded = self.release(
            [self.deb_asset, self.bundle_asset, self.manifest_asset], draft=True)
        published = self.complete()
        with patch('registry.backup.api', side_effect=[uploaded, published]) as api, \
                patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, draft, self.candidate, self.root / 'work')
        run.assert_called_once()
        self.assertEqual(api.call_args_list, [
            call('/42'),
            call('/42', method='PATCH', payload={'draft': False, 'make_latest': 'false'}),
        ])

    def test_partial_native_assets_only_upload_the_missing_asset(self):
        release = self.release([self.deb_asset, self.bundle_asset])
        with patch('registry.backup.api', return_value=self.complete()) as api, \
                patch('registry.backup.subprocess.run') as run:
            backup.publish(self.build, release, self.candidate, self.root / 'work')
        run.assert_called_once()
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ['gh', 'release', 'upload', self.tag])
        self.assertEqual(command[4:-2], [
            str(self.root / 'work' / self.manifest_name),
        ])
        api.assert_called_once_with('/42')

    def test_failed_native_verification_keeps_draft_private(self):
        draft = self.release([self.deb_asset], draft=True)
        bad = self.release([
            self.deb_asset,
            dict(self.bundle_asset, digest='sha256:' + '0' * 64),
            self.manifest_asset,
        ], draft=True)
        with patch('registry.backup.api', return_value=bad) as api, \
                patch('registry.backup.subprocess.run') as run:
            with self.assertRaises(ValueError):
                backup.publish(self.build, draft, self.candidate, self.root / 'work')
        run.assert_called_once()
        api.assert_called_once_with('/42')

    def test_conflicting_native_asset_is_not_overwritten(self):
        bad_bundle = dict(self.bundle_asset, digest='sha256:' + '0' * 64)
        release = self.release(
            [self.deb_asset, bad_bundle, self.manifest_asset], draft=True)
        with patch('registry.backup.api') as api, patch('registry.backup.subprocess.run') as run:
            with self.assertRaises(ValueError):
                backup.publish(self.build, release, self.candidate, self.root / 'work')
        api.assert_not_called()
        run.assert_not_called()

    def test_inconsistent_native_assets_without_candidate_are_rejected(self):
        release = self.release([
            self.deb_asset,
            self.bundle_asset,
            dict(self.manifest_asset, digest='sha256:' + '0' * 64),
        ])
        with patch('registry.backup.api') as api, patch('registry.backup.subprocess.run') as run:
            with self.assertRaises(ValueError):
                backup.publish(self.build, release, None, self.root / 'work')
        api.assert_not_called()
        run.assert_not_called()

    def test_missing_native_without_candidate_downloads_published_deb(self):
        release = self.release([self.deb_asset])
        calls = []

        def fake_run(command, **kwargs):
            calls.append(command)
            if command[0] == 'curl':
                Path(command[command.index('--output') + 1]).write_bytes(
                    self.candidate.read_bytes())
            return subprocess.CompletedProcess(command, 0)

        with patch('registry.backup.api', return_value=self.complete()) as api, \
                patch('registry.backup.subprocess.run', side_effect=fake_run):
            backup.publish(self.build, release, None, self.root / 'work')
        curls = [command for command in calls if command[0] == 'curl']
        self.assertEqual(len(curls), 1)
        self.assertEqual(curls[0][-1], self.deb_asset['browser_download_url'])
        uploads = [command for command in calls if command[0] == 'gh']
        self.assertEqual(len(uploads), 1)
        self.assertEqual(set(uploads[0][4:-2]), {
            str(self.root / 'work' / self.bundle_name),
            str(self.root / 'work' / self.manifest_name),
        })
        api.assert_called_once_with('/42')

    def test_missing_native_falls_back_to_recovery(self):
        release = self.release([self.deb_asset])
        calls = []

        def fake_run(command, **kwargs):
            calls.append(command)
            if command[0] == 'curl':
                if command[-1].startswith('https://github.com/'):
                    raise subprocess.CalledProcessError(22, command)
                Path(command[command.index('--output') + 1]).write_bytes(
                    self.candidate.read_bytes())
            return subprocess.CompletedProcess(command, 0)

        with patch('registry.backup.api', return_value=self.complete()) as api, \
                patch('registry.backup.subprocess.run', side_effect=fake_run):
            backup.publish(self.build, release, None, self.root / 'work')
        self.assertTrue(any(
            command[0] == 'curl' and command[-1] == self.build['source_url']
            for command in calls))
        self.assertTrue(any(command[0] == 'gh' for command in calls))
        api.assert_called_once_with('/42')

    @patch.dict(os.environ, GITHUB_SHA='a' * 40)
    def test_reconcile_archives_deb_and_native_for_a_new_build(self):
        index = self.root / 'index.json'
        index.write_text(json.dumps({'schema': 1, 'builds': [self.build]}))
        draft = self.release([])
        uploaded = self.release(
            [self.deb_asset, self.bundle_asset, self.manifest_asset], draft=True)
        published = self.complete()
        with patch('registry.backup.releases', return_value={}), \
                patch('registry.backup.api', side_effect=[draft, uploaded, published]) as api, \
                patch('registry.backup.subprocess.run') as run:
            backup.reconcile(index, self.candidate)
        run.assert_called_once()
        command = run.call_args.args[0]
        self.assertEqual(command[:4], ['gh', 'release', 'upload', self.tag])
        self.assertEqual(len(command[4:-2]), 3)
        self.assertEqual(
            [entry.kwargs.get('method') for entry in api.call_args_list],
            ['POST', None, 'PATCH'])


if __name__ == '__main__':
    unittest.main()
