"""Sample official DEB sources without downloading packages or changing the catalog."""

import argparse
from contextlib import closing
from datetime import datetime, timezone
from http.client import HTTPException, HTTPSConnection
import json
from pathlib import Path
from queue import Empty, Queue
import re
from threading import Thread
import time

from registry.backup import names
from registry.maintain import records


HOST = 'qqdl.gtimg.cn'
ORIGIN = f'https://{HOST}'
PREFIX = 72  # ar signature, first member header and debian-binary contents
WORKERS = 4
SOCKET_TIMEOUT = 5
TOTAL_TIMEOUT = 60
RETRY_DELAY = 0.5


def official(build):
    url = build.get('source_url')
    if (not isinstance(url, str) or len(url) > 2048 or not url.startswith(ORIGIN)
            or not re.fullmatch(r'/qqfile/(?:[A-Za-z0-9_-][A-Za-z0-9_.-]*/)*'
                                r'[A-Za-z0-9_-][A-Za-z0-9_.-]*\.deb', url[len(ORIGIN):])
            or type(build.get('size')) is not int or build['size'] < PREFIX):
        return False
    try:
        names(build)  # Same build, version, digest and size rules as release archival.
    except (KeyError, TypeError, ValueError):
        return False
    return True


def matches(response, size):
    length = response.getheader('Content-Length')
    span = response.getheader('Content-Range')
    if (response.getheader('Content-Encoding', 'identity').lower() != 'identity'
            or response.getheader('Transfer-Encoding') is not None):
        return False
    if response.status == 206:
        if span != f'bytes 0-{PREFIX - 1}/{size}' or length != str(PREFIX):
            return False
    elif response.status != 200 or span is not None or length != str(size):
        return False
    # Even a server ignoring Range must never cause a full package read.
    data = response.read(PREFIX)
    return (data[:8] == b'!<arch>\n'
            and data[8:24].rstrip(b' ') in (b'debian-binary', b'debian-binary/')
            and data[56:66].strip() == b'4' and data[66:] == b'`\n2.0\n')


def probe(build, deadline):
    code = None
    for delay in (0, RETRY_DELAY):
        if delay:
            if time.monotonic() + delay >= deadline:
                break
            time.sleep(delay)
        timeout = min(SOCKET_TIMEOUT, deadline - time.monotonic())
        if timeout <= 0:
            break
        previous = code
        code = None
        try:
            # Fixed TLS origin and origin-form requests; http.client never follows redirects.
            with closing(HTTPSConnection(HOST, timeout=timeout)) as conn:
                conn.request('GET', build['source_url'][len(ORIGIN):], headers={
                    'Range': f'bytes=0-{PREFIX - 1}', 'Accept-Encoding': 'identity',
                    'User-Agent': 'lqpm-source-monitor',
                })
                with conn.getresponse() as response:
                    code = response.status
                    if code in (200, 206):
                        return ('available' if matches(response, build['size']) else 'unknown'), code
                    # CDN edges can disagree; confirm denial on a fresh connection.
                    if code in (403, 404, 410):
                        if code == previous:
                            return 'unavailable', code
                    elif code != 408 and not 500 <= code < 600:
                        break
                    if response.getheader('Retry-After') is not None:
                        break
        except (OSError, HTTPException):
            pass
    return 'unknown', code


def snapshot(index):
    jobs, done = Queue(), Queue()
    builds = {}
    for digest, build in records(index).items():
        if official(build):
            jobs.put((digest, build))
            builds[digest] = dict(source_url=build['source_url'], status='unknown', http_status=None)

    deadline = time.monotonic() + TOTAL_TIMEOUT

    def worker():
        while time.monotonic() < deadline:
            try:
                digest, build = jobs.get_nowait()
            except Empty:
                return
            try:
                done.put((digest, *probe(build, deadline)))
            except Exception as exc:
                done.put(exc)
                return

    # Socket timeouts cannot bound DNS or a trickling response. Daemon workers
    # cannot hold up CLI exit, and only this thread writes the snapshot.
    for _ in range(min(WORKERS, len(builds))):
        Thread(target=worker, daemon=True).start()
    for _ in builds:
        try:
            result = done.get(timeout=max(0, deadline - time.monotonic()))
        except Empty:
            break
        if isinstance(result, Exception):
            raise result
        digest, status, code = result
        builds[digest].update(status=status, http_status=code)

    checked = datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
    return dict(schema=1, checked_at=checked, builds=builds)


def write_status(index, output):
    if output.is_symlink() or output.exists() and output.samefile(index):
        raise ValueError('status must be a separate file')
    data = snapshot(index)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(data, indent=2) + '\n', encoding='utf-8')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--index', type=Path, default=Path('catalog/index.json'))
    parser.add_argument('--output', type=Path, default=Path('site/status.json'))
    args = parser.parse_args()
    write_status(args.index, args.output)
