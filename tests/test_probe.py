from datetime import datetime
from http.client import HTTPResponse, IncompleteRead
from io import BytesIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Event
import time
import unittest
from unittest.mock import Mock, patch

from registry import probe


URL = 'https://qqdl.gtimg.cn/qqfile/QQNT/9.9.38/beta/abcd/linuxqq_3.2.36-55723_amd64.deb'
BUILD = dict(version='3.2.36-55723', arch='amd64', sha256='a' * 64, size=2048,
             demo=False, source_url=URL)
DEB = (b'!<arch>\n' + b'debian-binary'.ljust(16) + b'0'.ljust(12)
       + b'0'.ljust(6) * 2 + b'100644'.ljust(8) + b'4'.ljust(10) + b'`\n2.0\n')
PARTIAL = {'Content-Range': 'bytes 0-71/2048', 'Content-Length': '72'}


def response(status=206, headers=PARTIAL, body=DEB):
    lines = [f'HTTP/1.1 {status} Test', *(f'{k}: {v}' for k, v in headers.items()), '', '']
    sock = Mock()
    sock.makefile.return_value = BytesIO('\r\n'.join(lines).encode() + body)
    reply = HTTPResponse(sock)
    reply.begin()
    reply.read = Mock(wraps=reply.read)
    return reply


class SourceMonitor(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.index = Path(tmp.name) / 'index.json'
        self.output = Path(tmp.name) / 'site' / 'status.json'
        self.catalog([BUILD])
        transport = patch('registry.probe.HTTPSConnection')
        self.connect = transport.start()
        self.addCleanup(transport.stop)
        self.conn = self.connect.return_value
        delay = patch('registry.probe.RETRY_DELAY', 0)
        delay.start()
        self.addCleanup(delay.stop)

    def catalog(self, builds):
        self.index.write_text(json.dumps(dict(schema=1, builds=builds)))

    def check(self, *results):
        self.connect.reset_mock()
        self.conn.getresponse.side_effect = results
        return probe.probe(BUILD, time.monotonic() + 10)

    def test_range_get_checks_debian_binary(self):
        for name in (b'debian-binary ', b'debian-binary/'):
            reply = response(body=DEB.replace(b'debian-binary ', name))
            self.assertEqual(self.check(reply), ('available', 206))
            self.connect.assert_called_once_with('qqdl.gtimg.cn', timeout=probe.SOCKET_TIMEOUT)
            request = self.conn.request.call_args
            self.assertEqual(request.args, ('GET', URL.removeprefix('https://qqdl.gtimg.cn')))
            self.assertEqual(request.kwargs['headers']['Range'], 'bytes=0-71')
            self.assertEqual(request.kwargs['headers']['Accept-Encoding'], 'identity')
            reply.read.assert_called_once_with(72)
            self.conn.close.assert_called_once()

    def test_ignored_range_never_reads_the_full_package(self):
        reply = response(200, {'Content-Length': '2048'}, DEB.ljust(2048))
        self.assertEqual(self.check(reply), ('available', 200))
        reply.read.assert_called_once_with(72)
        self.assertTrue(reply.closed)

    def test_unexpected_bytes_and_sizes_are_inconclusive(self):
        for body in [b'<html>'.ljust(72), DEB[:-1], DEB.replace(b'debian', b'ubuntu'),
                     DEB.replace(b'4 ', b'5 '), DEB[:-4] + b'1.0\n']:
            with self.subTest(body=body):
                self.assertEqual(self.check(response(body=body)), ('unknown', 206))
        for status, headers in [
            (200, {}), (200, {'Content-Length': '72'}), (200, PARTIAL),
            (206, {'Content-Length': '72'}),
            (206, {'Content-Range': 'bytes 0-71/2048'}),
            (206, {**PARTIAL, 'Content-Length': '73'}),
            (206, {**PARTIAL, 'Content-Range': 'bytes 0-71/2049'}),
            (206, {**PARTIAL, 'Content-Range': 'bytes 1-72/2048'}),
            (206, {**PARTIAL, 'Content-Range': 'bytes 0-72/2048'}),
            (206, {**PARTIAL, 'Content-Encoding': 'gzip'}),
            (206, {**PARTIAL, 'Transfer-Encoding': 'chunked'}),
        ]:
            with self.subTest(status=status, headers=headers):
                self.assertEqual(self.check(response(status, headers)), ('unknown', status))

    def test_only_confirmed_denial_or_absence_is_unavailable(self):
        for code in (403, 404, 410):
            with self.subTest(code=code):
                first, second = response(code), response(code)
                self.assertEqual(self.check(first, second), ('unavailable', code))
                first.read.assert_not_called()
                second.read.assert_not_called()
                self.assertEqual(self.check(response(code), response()), ('available', 206))
                self.assertEqual(self.check(response(code), TimeoutError()), ('unknown', None))
        self.assertEqual(self.check(response(404), response(503)), ('unknown', 503))
        self.assertEqual(self.check(response(503), response(404)), ('unknown', 404))

    def test_redirects_rate_limits_and_other_uncertainty(self):
        for code in (301, 302, 307, 308, 400, 401, 403, 416, 429, 503):
            with self.subTest(code=code):
                headers = {'Location': 'https://example.org/'} if code < 400 else {'Retry-After': '300'}
                reply = response(code, headers)
                self.assertEqual(self.check(reply), ('unknown', code))
                reply.read.assert_not_called()
                self.assertEqual(self.conn.request.call_count, 1)

    def test_transient_failures_retry_once_and_can_recover(self):
        for error in [TimeoutError(), ConnectionResetError(), IncompleteRead(b'')]:
            with self.subTest(error=error):
                self.assertEqual(self.check(error, error), ('unknown', None))
                self.assertEqual(self.connect.call_count, 2)
                self.assertEqual(self.check(error, response()), ('available', 206))
        for code in (408, 500, 502, 503):
            with self.subTest(code=code):
                self.assertEqual(self.check(response(code), response(code)), ('unknown', code))
                self.assertEqual(self.connect.call_count, 2)
                self.assertEqual(self.check(response(code), response()), ('available', 206))

    @patch('registry.probe.WORKERS', 1)
    def test_timeout_does_not_mask_other_builds(self):
        builds = [dict(BUILD, sha256=c * 64) for c in 'abc']
        self.catalog(builds)
        self.conn.getresponse.side_effect = [
            TimeoutError(), TimeoutError(), response(403), response(403), response(),
        ]
        result = probe.snapshot(self.index)
        for build, (status, code) in zip(builds, [
            ('unknown', None), ('unavailable', 403), ('available', 206),
        ]):
            self.assertEqual(result['builds'][build['sha256']],
                             dict(source_url=URL, status=status, http_status=code))

    def test_only_valid_official_builds_are_contacted_or_emitted(self):
        invalid_urls = [
            None, 1, URL.replace('https:', 'http:'), URL.replace('cn/', 'cn:443/'),
            URL.replace('cn/', 'cn@other.org/'), URL.replace('cn/', 'cn.example.org/'),
            URL.replace('qqfile/', 'other/'), URL.replace('beta', '..'),
            URL.replace('beta', '%2e%2e'), URL.replace('beta', '.'), URL.replace('beta', ''),
            URL.replace('beta', 'beta\n'), URL.replace('beta', 'a\\b'),
            URL + '?private', URL + '#private', URL + '?', URL + '#', URL + '.exe',
        ]
        changes = [dict(source_url=url) for url in invalid_urls]
        changes += [dict(demo=True), dict(demo=0), dict(arch='arm64'), dict(size=71),
                    dict(size=2048.0), dict(size=2 << 30), dict(version='../3.2.36-55723')]
        bad = [dict(BUILD, sha256=f'{n:064x}', **fields) for n, fields in enumerate(changes)]
        self.catalog([*bad, dict(BUILD, sha256='abc'), BUILD])
        original = self.index.read_bytes()
        self.conn.getresponse.return_value = response()
        probe.write_status(self.index, self.output)
        self.assertEqual(self.index.read_bytes(), original)
        self.assertEqual(self.connect.call_count, 1)
        result = json.loads(self.output.read_text())
        checked = result.pop('checked_at')
        self.assertRegex(checked, r'^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$')
        datetime.strptime(checked, '%Y-%m-%dT%H:%M:%SZ')
        self.assertEqual(result, dict(schema=1, builds={
            BUILD['sha256']: dict(source_url=URL, status='available', http_status=206)
        }))

    @patch('registry.probe.TOTAL_TIMEOUT', 0.2)
    def test_global_deadline_bounds_stuck_workers_and_keeps_all_keys(self):
        builds = [dict(BUILD, sha256=f'{i:064x}') for i in range(probe.WORKERS + 3)]
        self.catalog(builds)
        release = Event()

        def blocked(build, deadline):
            release.wait(5)
            return 'available', 206

        with patch('registry.probe.probe', side_effect=blocked) as run:
            start = time.monotonic()
            try:
                result = probe.snapshot(self.index)
            finally:
                release.set()
            self.assertLess(time.monotonic() - start, 2)
            self.assertGreater(run.call_count, 0)
            self.assertLessEqual(run.call_count, probe.WORKERS)
        self.assertEqual(result['builds'], {
            build['sha256']: dict(source_url=URL, status='unknown', http_status=None)
            for build in builds
        })

    def test_catalog_is_never_the_output(self):
        original = self.index.read_bytes()
        with self.assertRaises(ValueError):
            probe.write_status(self.index, self.index)
        self.assertEqual(self.index.read_bytes(), original)
        self.connect.assert_not_called()

    def test_invalid_catalog_does_not_publish(self):
        self.catalog([BUILD, BUILD])
        with self.assertRaises(ValueError):
            probe.write_status(self.index, self.output)
        self.assertFalse(self.output.exists())
        self.connect.assert_not_called()
