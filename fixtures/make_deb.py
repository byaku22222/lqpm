#!/usr/bin/env python3
"""Generate a small, deterministic DEB containing text fixtures."""

import argparse
import gzip
import io
import json
import lzma
import re
import tarfile
from pathlib import Path

VERSION = '3.2.35-54395'
APP = './opt/QQ/resources/app/'
NATIVE = ('libbugly.so', 'libcrbase.so', 'sharp-lib/libvips-cpp.so.42', 'wrapper.node')


def tar(entries):
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode='w', format=tarfile.GNU_FORMAT) as archive:
        for path, content in entries:
            info = tarfile.TarInfo(path)
            if isinstance(content, str):
                info.type = tarfile.SYMTYPE
                info.linkname = content
                archive.addfile(info)
            else:
                info.mode = 0o755 if path.endswith('/qq') else 0o644
                info.size = len(content)
                archive.addfile(info, io.BytesIO(content))
    return output.getvalue()


def member(name, data):
    header = f'{name:<16}{0:<12}{0:<6}{0:<6}{100644:<8}{len(data):<10}`\n'
    return header.encode('ascii') + data + b'\n' * (len(data) % 2)


def build_deb(version=VERSION, variant='', *, escape_entry=False, duplicate_entry=False,
              evil_symlink=False):
    if not re.fullmatch(r'\d+\.\d+\.\d+-\d+', version):
        raise ValueError('expected a full version such as 3.2.35-54395')
    control = (f'Package: linuxqq-fixture\nVersion: {version}\nArchitecture: amd64\n'
               'Maintainer: LQPM <test@example.invalid>\nDescription: Synthetic test files\n')
    metadata = {'name': 'QQ', 'version': version, 'fixtureVariant': variant, 'synthetic': True}
    entries = [
        ('./usr/share/doc/fixture', b'outside package root\n'),
        ('./opt/QQ/qq', b'LQPM fixture\n'),
        (APP + 'package.json', json.dumps(metadata, sort_keys=True).encode()),
        (APP + 'data/notes.txt', b'LQPM fixture\n'),
        (APP + 'sharp-lib/libvips-cpp.so', 'libvips-cpp.so.42'),
    ]
    for path in NATIVE:
        content = f'LQPM fixture: {path} {version} {variant}\n'.encode()
        entries.append((APP + path, content))
    if duplicate_entry:
        entries.append((APP + 'data/notes.txt', b'duplicate'))
    if escape_entry:
        entries.append(('../lqpm-escape.txt', b'outside'))
    if evil_symlink:
        entries.append((APP + 'escape-link', '/etc/passwd'))
    header = tar([('./control', control.encode())])
    return b''.join((b'!<arch>\n', member('debian-binary', b'2.0\n'),
                     member('control.tar.gz', gzip.compress(header, mtime=0)),
                     member('data.tar.xz', lzma.compress(tar(entries), preset=1))))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--version', default=VERSION)
    parser.add_argument('--variant', default='')
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(build_deb(args.version, args.variant))
