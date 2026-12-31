"""Build and validate deterministic native runtime bundles for pinned releases."""

from hashlib import sha256
import json
import lzma
import os
from pathlib import Path
import re
import tarfile
import tempfile

REPO = 'byaku22222/lqpm'
SCHEMA = 1
APP_PREFIX = 'resources/app/'
NATIVE_FILES = (
    'libbugly.so',
    'libcrbase.so',
    'sharp-lib/libvips-cpp.so.42',
    'wrapper.node',
)
XZ_PRESET = 6
XZ_CHECK = lzma.CHECK_CRC64
MAX_DEB = 1 << 30
MAX_FILE = 1 << 30
MAX_BUNDLE = 1 << 30
MAX_ENTRIES = 100_000


def release_tag(build):
    """Return the pinned release tag for a catalog build."""
    version = build.get('version')
    digest = build.get('sha256')
    size = build.get('size')
    if (build.get('demo') is not False or build.get('arch') != 'amd64'
            or not isinstance(version, str)
            or re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+-[0-9]+', version) is None
            or not isinstance(digest, str)
            or re.fullmatch(r'[a-f0-9]{64}', digest) is None
            or not isinstance(size, int) or isinstance(size, bool)
            or not 0 < size <= MAX_DEB):
        raise ValueError('unsupported catalog entry')
    return f'linuxqq-{version}-amd64-{digest[:12]}'


def names(build):
    """Return the two native asset names for a catalog build."""
    release_tag(build)
    version = build['version']
    return (
        f'linuxqq_{version}_amd64_native.tar.xz',
        f'linuxqq_{version}_amd64_native.json',
    )


def urls(build):
    """Return the fixed Release URLs for a build's DEB and native assets."""
    tag = release_tag(build)
    bundle, manifest = names(build)
    base = f'https://github.com/{REPO}/releases/download/{tag}'
    return {
        'tag': tag,
        'deb': f'{base}/linuxqq_{build["version"]}_amd64.deb',
        'bundle': f'{base}/{bundle}',
        'manifest': f'{base}/{manifest}',
    }


def _validate_path(path):
    if (not isinstance(path, str) or not path or len(path) > 4096
            or '\\' in path or any(ord(c) < 32 or ord(c) == 127 for c in path)):
        raise ValueError('invalid catalog path')
    try:
        path.encode('utf-8')
    except UnicodeEncodeError as exc:
        raise ValueError('invalid catalog path') from exc
    for part in path.split('/'):
        if part in ('', '.', '..') or len(part.encode('utf-8')) > 255:
            raise ValueError('invalid catalog path')


def manifest(build):
    """Return the four native records from the trusted catalog, relative to app."""
    release_tag(build)
    files = build.get('files')
    if not isinstance(files, list):
        raise ValueError('catalog build has no file manifest')
    required = [APP_PREFIX + name for name in NATIVE_FILES]
    profiles = build.get('profiles')
    if profiles is not None:
        if not isinstance(profiles, dict):
            raise ValueError('invalid catalog profiles')
        if 'native' in profiles:
            profile = profiles['native']
            if (not isinstance(profile, list)
                    or any(not isinstance(path, str) for path in profile)
                    or len(profile) != len(set(profile))
                    or set(profile) != set(required)):
                raise ValueError(
                    'native profile does not match the four native files'
                )
    by_path = {}
    for record in files:
        if (not isinstance(record, dict)
                or set(record) != {'path', 'size', 'sha256', 'executable'}):
            raise ValueError('invalid catalog file record')
        path = record.get('path')
        _validate_path(path)
        if path in by_path:
            raise ValueError(f'duplicate catalog file: {path}')
        size = record.get('size')
        if (not isinstance(size, int) or isinstance(size, bool)
                or not 0 <= size <= MAX_FILE):
            raise ValueError(f'invalid catalog file size: {path}')
        digest = record.get('sha256')
        if (not isinstance(digest, str)
                or re.fullmatch(r'[a-f0-9]{64}', digest) is None):
            raise ValueError(f'invalid catalog file digest: {path}')
        if not isinstance(record.get('executable'), bool):
            raise ValueError(f'invalid catalog executable flag: {path}')
        by_path[path] = record
    result = []
    for path in sorted(required):
        record = by_path.get(path)
        if record is None:
            raise ValueError(f'missing native file in catalog: {path}')
        result.append({
            'path': path[len(APP_PREFIX):],
            'size': record['size'],
            'sha256': record['sha256'],
            'executable': record['executable'],
        })
    result.sort(key=lambda item: item['path'])
    return result


def document(build, bundle):
    """Return the canonical, timestamp-free native manifest bytes."""
    files = manifest(build)
    bundle_name, _ = names(build)
    if not isinstance(bundle, dict) or set(bundle) != {'name', 'size', 'sha256'}:
        raise ValueError('invalid bundle descriptor')
    if bundle['name'] != bundle_name:
        raise ValueError('invalid bundle name')
    size = bundle['size']
    if (not isinstance(size, int) or isinstance(size, bool)
            or not 0 < size <= MAX_BUNDLE):
        raise ValueError('invalid bundle size')
    digest = bundle['sha256']
    if (not isinstance(digest, str)
            or re.fullmatch(r'[a-f0-9]{64}', digest) is None):
        raise ValueError('invalid bundle digest')
    payload = {
        'schema': SCHEMA,
        'version': build['version'],
        'arch': build['arch'],
        'deb_sha256': build['sha256'],
        'bundle': {'name': bundle['name'], 'size': size, 'sha256': digest},
        'files': files,
    }
    return (json.dumps(payload, indent=2) + '\n').encode('utf-8')


def verify_manifest(build, data, raw=None):
    """Validate a parsed native manifest against the catalog and return its bundle."""
    if (not isinstance(data, dict)
            or set(data) != {'schema', 'version', 'arch', 'deb_sha256', 'bundle', 'files'}):
        raise ValueError('invalid native manifest')
    if data['schema'] != SCHEMA or isinstance(data['schema'], bool):
        raise ValueError('invalid native manifest')
    if (data['version'] != build.get('version') or data['arch'] != build.get('arch')
            or data['deb_sha256'] != build.get('sha256')):
        raise ValueError('native manifest does not describe this build')
    bundle = data['bundle']
    if not isinstance(bundle, dict):
        raise ValueError('invalid native manifest')
    expected = document(build, bundle)
    if raw is not None and bytes(raw) != expected:
        raise ValueError('non-canonical native manifest')
    if data != json.loads(expected.decode('utf-8')):
        raise ValueError('invalid native manifest')
    return {'name': bundle['name'], 'size': bundle['size'], 'sha256': bundle['sha256']}


def _checksum(path):
    digest = sha256()
    with path.open('rb') as source:
        for chunk in iter(lambda: source.read(1 << 20), b''):
            digest.update(chunk)
    return digest.hexdigest()


def _clean(name):
    if (not isinstance(name, str) or not name or name.startswith('/')
            or '\\' in name or '\0' in name):
        raise ValueError('unsafe path in DEB')
    parts = []
    for part in name.split('/'):
        if part in ('', '.'):
            continue
        if part == '..':
            raise ValueError('path traversal in DEB')
        if any(ord(c) < 32 or ord(c) == 127 for c in part):
            raise ValueError('unsafe path in DEB')
        try:
            encoded = part.encode('utf-8')
        except UnicodeEncodeError as exc:
            raise ValueError('unsafe path in DEB') from exc
        if len(encoded) > 255:
            raise ValueError('unsafe path in DEB')
        parts.append(part)
    cleaned = '/'.join(parts)
    if len(cleaned) > 4096:
        raise ValueError('unsafe path in DEB')
    return cleaned


def _validate_link(target, path):
    if (not isinstance(target, str) or not target or target.startswith('/')
            or '\\' in target or '\0' in target
            or any(ord(c) < 32 or ord(c) == 127 for c in target)
            or '..' in target.split('/')):
        raise ValueError(f'unsafe link target in DEB: {path}')


def _ar_entries(stream, total):
    stream.seek(0)
    if stream.read(8) != b'!<arch>\n':
        raise ValueError('not a Debian archive')
    long_names = b''
    entries = []
    offset = 8
    while offset < total:
        stream.seek(offset)
        header = stream.read(60)
        if len(header) != 60:
            raise ValueError('truncated ar header')
        if header[58:60] != b'`\n':
            raise ValueError('invalid ar header')
        try:
            raw_name = header[:16].decode('ascii').rstrip()
            size_text = header[48:58].decode('ascii').strip()
        except UnicodeDecodeError as exc:
            raise ValueError('invalid ar header') from exc
        if re.fullmatch(r'[0-9]+', size_text) is None:
            raise ValueError('invalid ar member size')
        size = int(size_text)
        if size > MAX_DEB:
            raise ValueError('ar member too large')
        data_offset = offset + 60
        if data_offset + size > total:
            raise ValueError('truncated ar member')
        name = None
        payload_offset = data_offset
        payload_size = size
        if raw_name == '//':
            long_names = stream.read(size)
        elif raw_name.startswith('#1/'):
            try:
                name_len = int(raw_name[3:])
            except ValueError as exc:
                raise ValueError('invalid extended ar name') from exc
            if name_len <= 0 or name_len > size:
                raise ValueError('invalid extended ar name')
            stream.seek(data_offset)
            try:
                name = stream.read(name_len).rstrip(b'\0').decode('utf-8')
            except UnicodeDecodeError as exc:
                raise ValueError('invalid extended ar name') from exc
            payload_offset = data_offset + name_len
            payload_size = size - name_len
        elif raw_name.startswith('/') and raw_name[1:].isdigit():
            index = int(raw_name[1:])
            if index >= len(long_names):
                raise ValueError('invalid long ar name reference')
            end = long_names.find(b'/\n', index)
            if end < 0:
                end = len(long_names)
            try:
                name = long_names[index:end].decode('utf-8')
            except UnicodeDecodeError as exc:
                raise ValueError('invalid long ar name') from exc
        else:
            name = raw_name.rstrip('/')
        if name:
            entries.append((name, payload_offset, payload_size))
        offset = data_offset + size + (size & 1)
    return entries


def _payload(stream):
    total = stream.seek(0, os.SEEK_END)
    entries = _ar_entries(stream, total)
    names = [name for name, _, _ in entries]
    if len(names) != len(set(names)):
        raise ValueError('duplicate ar member')
    binaries = [entry for entry in entries if entry[0] == 'debian-binary']
    if len(binaries) != 1 or binaries[0][2] != 4:
        raise ValueError('invalid debian-binary member')
    stream.seek(binaries[0][1])
    if stream.read(4) != b'2.0\n':
        raise ValueError('unsupported Debian format')
    data = [entry for entry in entries if entry[0].startswith('data.tar')]
    if len(data) != 1:
        raise ValueError('missing or duplicate data.tar member')
    return data[0]


def _tar_mode(name):
    if name == 'data.tar':
        return 'r|'
    if name.endswith('.tar.xz'):
        return 'r|xz'
    if name.endswith('.tar.gz'):
        return 'r|gz'
    if name.endswith('.tar.bz2'):
        return 'r|bz2'
    if name.endswith('.tar.zst'):
        try:
            import compression.zstd  # noqa: F401
        except ImportError as exc:
            raise ValueError(
                'zstd-compressed DEB data requires Python 3.14+ with compression.zstd'
            ) from exc
        return 'r|zst'
    raise ValueError(f'unsupported DEB data compression: {name}')


class _Limited:
    def __init__(self, stream, offset, size):
        self._stream = stream
        self._offset = offset
        self._size = size
        self._position = 0

    def read(self, amount=-1):
        remaining = self._size - self._position
        if remaining <= 0:
            return b''
        if amount is None or amount < 0 or amount > remaining:
            amount = remaining
        self._stream.seek(self._offset + self._position)
        data = self._stream.read(amount)
        self._position += len(data)
        return data

    def tell(self):
        return self._position

    def seek(self, offset, whence=0):
        if whence == 0:
            position = offset
        elif whence == 1:
            position = self._position + offset
        elif whence == 2:
            position = self._size + offset
        else:
            raise ValueError('invalid seek origin')
        if position < 0:
            raise ValueError('negative seek position')
        self._position = min(position, self._size)
        return self._position

    def readable(self):
        return True

    def seekable(self):
        return True

    def close(self):
        pass


def _stage(deb, build, files, root):
    if (not deb.is_file() or deb.is_symlink() or deb.stat().st_size != build['size']
            or _checksum(deb) != build['sha256']):
        raise ValueError(f"invalid DEB for {build['version']}")
    expected = {
        'opt/QQ/' + APP_PREFIX + record['path']: record for record in files
    }
    ancestors = set()
    for path in expected:
        parts = path.split('/')
        for index in range(1, len(parts)):
            ancestors.add('/'.join(parts[:index]))
    staged = {}
    seen = set()
    with deb.open('rb') as stream:
        name, offset, size = _payload(stream)
        mode = _tar_mode(name)
        limited = _Limited(stream, offset, size)
        try:
            with tarfile.open(fileobj=limited, mode=mode) as archive:
                count = 0
                for member in archive:
                    count += 1
                    if count > MAX_ENTRIES:
                        raise ValueError('too many DEB payload entries')
                    path = _clean(member.name)
                    if path in expected or path in ancestors:
                        if member.issym() or member.islnk():
                            raise ValueError(f'unsafe link in DEB: {path}')
                        if path in expected:
                            if not member.isfile():
                                raise ValueError(
                                    f'native file is not a regular file: {path}'
                                )
                        elif not member.isdir():
                            raise ValueError(f'unsafe native path in DEB: {path}')
                    if not path.startswith('opt/QQ/'):
                        continue
                    relative = path[len('opt/QQ/'):]
                    if not relative:
                        continue
                    if relative in seen:
                        raise ValueError(f'duplicate payload path: {relative}')
                    seen.add(relative)
                    if path not in expected:
                        if member.issym():
                            _validate_link(member.linkname, path)
                        elif member.islnk():
                            raise ValueError(f'unsafe hard link in DEB: {path}')
                        continue
                    record = expected[path]
                    if member.size != record['size']:
                        raise ValueError(
                            f"native file size mismatch: {record['path']}"
                        )
                    target = root / record['path']
                    target.parent.mkdir(parents=True, exist_ok=True)
                    source = archive.extractfile(member)
                    if source is None:
                        raise ValueError(
                            f"missing native file data: {record['path']}"
                        )
                    digest = sha256()
                    written = 0
                    with target.open('xb') as output:
                        while True:
                            chunk = source.read(1 << 20)
                            if not chunk:
                                break
                            written += len(chunk)
                            if written > record['size']:
                                raise ValueError(
                                    f"native file size mismatch: {record['path']}"
                                )
                            output.write(chunk)
                            digest.update(chunk)
                    if (written != record['size']
                            or digest.hexdigest() != record['sha256']):
                        raise ValueError(
                            f"native file digest mismatch: {record['path']}"
                        )
                    executable = bool(member.mode & 0o111)
                    if executable != record['executable']:
                        raise ValueError(
                            f"native executable mode mismatch: {record['path']}"
                        )
                    staged[record['path']] = target
                while archive.fileobj.read(1 << 20):
                    pass
        except ValueError:
            raise
        except (tarfile.TarError, lzma.LZMAError, EOFError, OSError) as exc:
            raise ValueError(f'invalid DEB data archive: {exc}') from exc
    missing = [record['path'] for record in files if record['path'] not in staged]
    if missing:
        raise ValueError(f"missing native file in DEB: {missing[0]}")
    return staged


def _write_bundle(staged, files, target):
    target.parent.mkdir(parents=True, exist_ok=True)
    with lzma.open(target, 'wb', format=lzma.FORMAT_XZ, check=XZ_CHECK,
                   preset=XZ_PRESET) as compressed:
        with tarfile.open(fileobj=compressed, mode='w',
                          format=tarfile.USTAR_FORMAT) as archive:
            for record in files:
                source = staged[record['path']]
                info = tarfile.TarInfo(record['path'])
                info.size = record['size']
                info.mode = 0o755 if record['executable'] else 0o644
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ''
                info.gname = ''
                info.type = tarfile.REGTYPE
                with source.open('rb') as handle:
                    archive.addfile(info, handle)


def create(build, deb, output):
    """Create the deterministic native tar.xz and manifest in output.

    The catalog build is trusted for sizes, digests and executable bits. The
    DEB must match its catalog size and SHA-256 before any native file is read.
    """
    files = manifest(build)
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    bundle_name, manifest_name = names(build)
    with tempfile.TemporaryDirectory(prefix='lqpm-native-') as temp:
        staged = _stage(Path(deb), build, files, Path(temp))
        bundle_path = output / bundle_name
        _write_bundle(staged, files, bundle_path)
    bundle = {
        'name': bundle_name,
        'size': bundle_path.stat().st_size,
        'sha256': _checksum(bundle_path),
    }
    manifest_path = output / manifest_name
    manifest_path.write_bytes(document(build, bundle))
    return {
        'tag': release_tag(build),
        'bundle': {
            'name': bundle_name,
            'path': bundle_path,
            'size': bundle['size'],
            'sha256': bundle['sha256'],
        },
        'manifest': {
            'name': manifest_name,
            'path': manifest_path,
            'size': manifest_path.stat().st_size,
            'sha256': _checksum(manifest_path),
        },
        'files': files,
    }
