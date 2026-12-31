"""Reconcile published amd64 DEBs and native bundles with GitHub Releases."""

from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from urllib.parse import urlsplit

from registry import native
from registry.maintain import records


REPO = 'byaku22222/lqpm'
MIRROR_REPO = 'soloxiaoye2022/QQ-Linux'
MARKER = '<!-- lqpm:deb:v1 -->'


def names(build):
    tag = native.release_tag(build)
    url = urlsplit(build['source_url'])
    if (url.scheme != 'https' or url.netloc != 'qqdl.gtimg.cn'
            or not re.fullmatch(r'/qqfile/[a-zA-Z0-9._/-]+\.deb', url.path)
            or url.query or url.fragment):
        raise ValueError('unsupported catalog entry')
    return tag, f'linuxqq_{build["version"]}_amd64.deb'


def checksum(path):
    h = sha256()
    with path.open('rb') as source:
        for chunk in iter(lambda: source.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def verify(path, build):
    if (not path.is_file() or path.is_symlink() or path.stat().st_size != build['size']
            or checksum(path) != build['sha256']):
        raise ValueError(f"invalid DEB for {build['version']}")


def mirror_url(build):
    version = build['version']
    return (f'https://github.com/{MIRROR_REPO}/releases/download/'
            f'{version}/QQ-{version}-amd64.deb')


def mirror_by_digest(build):
    """Find a pinned historical asset even when the mirror tag differs from
    the DEB's internal version (for example 3.2.32-260812 vs 3.2.32-52194)."""
    cmd = ['gh', 'api', f'repos/{MIRROR_REPO}/releases?per_page=100',
           '--paginate', '--slurp']
    pages = json.loads(subprocess.check_output(cmd, text=True))
    expected = 'sha256:' + build['sha256']
    for page in pages:
        for release in page:
            for asset in release.get('assets') or []:
                if (asset.get('state') == 'uploaded'
                        and asset.get('size') == build['size']
                        and asset.get('digest') == expected):
                    url = asset.get('browser_download_url')
                    if isinstance(url, str):
                        return url
    return None


def recover(build, path):
    # A mirror may recover an already pinned digest, never introduce a build.
    version = build['version']
    mirror = mirror_url(build)
    urls = [build['source_url'], mirror]
    discovered = False
    while urls:
        url = urls.pop(0)
        cmd = ['curl', '-q', '--fail', '--silent', '--show-error', '--proto', '=https',
               '--connect-timeout', '15', '--max-time', '120', '--max-filesize',
               str(build['size']), '--output', str(path)]
        if url != build['source_url']:
            cmd += ['--location', '--max-redirs', '3', '--proto-redir', '=https',
                    '--retry', '2', '--retry-all-errors', '--retry-max-time', '180']
        if subprocess.run([*cmd, url]).returncode:
            if url == mirror and not discovered:
                discovered = True
                try:
                    found = mirror_by_digest(build)
                except (OSError, ValueError, subprocess.SubprocessError):
                    found = None
                if found and found not in urls:
                    urls.append(found)
            continue
        try:
            verify(path, build)
        except ValueError:
            if url != build['source_url']:
                raise
            print(f'Upstream bytes differ for {version}; checking pinned backup', flush=True)
            continue
        return url
    raise RuntimeError(f'cannot recover {version} from upstream or mirror')


def api(endpoint, *, method='GET', payload=None, pages=False):
    cmd = ['gh', 'api', f'repos/{REPO}/releases{endpoint}', '--method', method]
    if pages:
        cmd += ['--paginate', '--slurp']
    if payload is not None:
        cmd += ['--input', '-']
    data = json.dumps(payload) if payload is not None else None
    return json.loads(subprocess.check_output(cmd, text=True, input=data))


def releases():
    result = {}
    for page in api('?per_page=100', pages=True):
        for release in page:
            tag = release['tag_name']
            if tag.startswith('linuxqq-'):
                if tag in result:
                    raise ValueError(f'duplicate release tag: {tag}')
                result[tag] = release
    return result


def _native_enabled(build):
    return 'files' in build or 'profiles' in build


def _assets(release, build):
    """Validate release ownership and the expected asset names, then index them."""
    tag, deb_name = names(build)
    if (release.get('tag_name') != tag or not (release.get('body') or '').startswith(MARKER)
            or (release.get('author') or {}).get('login') != 'github-actions[bot]'):
        raise ValueError(f'not a managed release: {tag}')
    known_bundle, known_manifest = native.names(build)
    if _native_enabled(build):
        bundle_name, manifest_name = known_bundle, known_manifest
    else:
        bundle_name = manifest_name = None
    # Native assets are always part of this Release layout, even for a legacy
    # catalog entry that predates the file manifest.
    allowed = {deb_name, known_bundle, known_manifest}
    found = {}
    for asset in release.get('assets') or []:
        if not isinstance(asset, dict):
            raise ValueError(f'conflicting release asset: {tag}')
        name = asset.get('name')
        if not isinstance(name, str) or name in found or name not in allowed:
            raise ValueError(f'conflicting release asset: {tag}')
        if asset.get('state') != 'uploaded':
            raise ValueError(f'conflicting release asset: {tag}')
        found[name] = asset
    deb = found.get(deb_name)
    if deb is not None and (deb.get('size') != build['size']
                            or deb.get('digest') != 'sha256:' + build['sha256']):
        raise ValueError(f'conflicting release asset: {tag}')
    return found, deb, bundle_name, manifest_name


def _digest_hex(asset):
    digest = asset.get('digest')
    if (not isinstance(digest, str) or not digest.startswith('sha256:')
            or re.fullmatch(r'[a-f0-9]{64}', digest[7:]) is None):
        raise ValueError('invalid asset digest')
    return digest[7:]


def _existing_native(build, found, bundle_name, manifest_name):
    """Validate complete native assets using API metadata only.

    The bundle asset digest is authoritative for the bundle bytes GitHub holds.
    The canonical manifest is then derived from that digest, so the manifest
    asset digest can be checked without downloading either asset.
    """
    bundle_asset = found.get(bundle_name)
    manifest_asset = found.get(manifest_name)
    if bundle_asset is None or manifest_asset is None:
        return False, None
    tag = names(build)[0]
    size = bundle_asset.get('size')
    if (not isinstance(size, int) or isinstance(size, bool)
            or not 0 < size <= native.MAX_BUNDLE):
        raise ValueError(f'conflicting release asset: {tag}')
    try:
        digest = _digest_hex(bundle_asset)
        bundle = {'name': bundle_name, 'size': size, 'sha256': digest}
        data = native.document(build, bundle)
    except ValueError as exc:
        raise ValueError(f'conflicting release asset: {tag}') from exc
    manifest_digest = sha256(data).hexdigest()
    if (manifest_asset.get('size') != len(data)
            or manifest_asset.get('digest') != 'sha256:' + manifest_digest):
        raise ValueError(f'conflicting release asset: {tag}')
    return True, {
        'bundle': {'name': bundle_name, 'size': size, 'sha256': digest},
        'manifest': {
            'name': manifest_name,
            'size': len(data),
            'sha256': manifest_digest,
        },
    }


def verified_asset(release, build, expected=None):
    tag = names(build)[0]
    found, deb, bundle_name, manifest_name = _assets(release, build)
    if deb is None:
        return False
    if bundle_name is None:
        return True
    if found.get(bundle_name) is None or found.get(manifest_name) is None:
        return False
    if expected is None:
        complete, _ = _existing_native(build, found, bundle_name, manifest_name)
        return complete
    for kind, name in (('bundle', bundle_name), ('manifest', manifest_name)):
        asset = found[name]
        info = expected[kind]
        if (asset.get('size') != info['size']
                or asset.get('digest') != 'sha256:' + info['sha256']):
            raise ValueError(f'conflicting release asset: {tag}')
    return True


def fetch(asset, path, size, digest):
    """Download one release asset and verify its exact size and SHA-256."""
    url = asset.get('browser_download_url')
    if not isinstance(url, str):
        raise ValueError('missing asset URL')
    parts = urlsplit(url)
    if (parts.scheme != 'https' or parts.netloc != 'github.com'
            or not parts.path.startswith(f'/{REPO}/releases/download/')
            or parts.query or parts.fragment):
        raise ValueError('unexpected asset URL')
    path = Path(path)
    cmd = ['curl', '-q', '--fail', '--silent', '--show-error', '--proto', '=https',
           '--location', '--max-redirs', '3', '--proto-redir', '=https',
           '--connect-timeout', '15', '--max-time', '600', '--max-filesize', str(size),
           '--output', str(path), url]
    subprocess.run(cmd, check=True)
    if (not path.is_file() or path.is_symlink() or path.stat().st_size != size
            or checksum(path) != digest):
        raise ValueError(f"invalid downloaded asset: {asset.get('name')}")
    return path


def _fetch_deb(build, asset, path):
    try:
        fetch(asset, path, build['size'], build['sha256'])
    except (OSError, ValueError, subprocess.CalledProcessError):
        print(f"Published DEB unavailable for {build['version']}; recovering", flush=True)
        return recover(build, path)
    return asset.get('browser_download_url')


def _stage_deb(build, staged, path):
    shutil.copyfile(staged, path)
    verify(path, build)
    return build['source_url']


def publish(build, release, staged, root):
    tag, deb_name = names(build)
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    native_enabled = _native_enabled(build)
    if release:
        found, deb_asset, bundle_name, manifest_name = _assets(release, build)
    else:
        found, deb_asset = {}, None
        bundle_name, manifest_name = (
            native.names(build) if native_enabled else (None, None)
        )

    deb_path = root / deb_name
    origin = None
    expected = None
    if native_enabled:
        if staged is not None:
            expected = native.create(build, staged, root)
        else:
            complete, info = _existing_native(build, found, bundle_name, manifest_name)
            if complete:
                expected = info
            else:
                if deb_asset is not None:
                    origin = _fetch_deb(build, deb_asset, deb_path)
                else:
                    origin = recover(build, deb_path)
                expected = native.create(build, deb_path, root)

    uploads = []
    if deb_asset is None:
        if staged is not None:
            origin = _stage_deb(build, staged, deb_path)
        elif origin is None:
            if deb_path.is_file():
                verify(deb_path, build)
                origin = build['source_url']
            else:
                origin = recover(build, deb_path)
        uploads.append(deb_path)

    if native_enabled:
        for kind, name in (('bundle', bundle_name), ('manifest', manifest_name)):
            asset = found.get(name)
            info = expected[kind]
            if asset is not None:
                if (asset.get('size') != info['size']
                        or asset.get('digest') != 'sha256:' + info['sha256']):
                    raise ValueError(f'conflicting release asset: {tag}')
            else:
                if 'path' not in info:
                    raise RuntimeError(f'missing native asset: {name}')
                uploads.append(Path(info['path']))

    if not release:
        body = (f"{MARKER}\nLinux QQ {build['version']} (amd64)\n\n"
                f"Source: {build['source_url']}\n\n"
                f"SHA-256: `{build['sha256']}`\n\nSize: {build['size']} bytes")
        if origin != build['source_url']:
            body += f'\n\nRecovered from: {origin}'
        release = api('', method='POST', payload={
            'tag_name': tag, 'target_commitish': os.environ['GITHUB_SHA'],
            'name': f"Linux QQ {build['version']} (amd64)", 'body': body, 'draft': True,
        })
        if release.get('assets'):
            raise ValueError(f'asset appeared during archival: {tag}')

    if uploads:
        subprocess.run(['gh', 'release', 'upload', tag,
                        *[str(path) for path in uploads], '--repo', REPO], check=True)
        release = api(f"/{release['id']}")
        if not verified_asset(release, build, expected):
            raise ValueError(f'missing uploaded asset: {tag}')

    if release['draft']:
        release = api(f"/{release['id']}", method='PATCH',
                      payload={'draft': False, 'make_latest': 'false'})
        if release['draft'] or not verified_asset(release, build, expected):
            raise ValueError(f'release not published: {tag}')

    found, deb_asset, _, _ = _assets(release, build)
    print(f"Verified {tag}: {deb_asset['browser_download_url']}", flush=True)


def reconcile(index, candidate):
    builds = records(index)
    existing = releases()
    staged = checksum(candidate) if candidate.is_file() else None
    if staged is not None:
        if staged not in builds:
            raise ValueError('candidate was not published in catalog')
        verify(candidate, builds[staged])
    failed = []
    for key, build in sorted(builds.items(), key=lambda item: item[0] != staged):
        if build['demo'] or not build.get('source_url'):
            continue
        try:
            tag, _ = names(build)
            with tempfile.TemporaryDirectory() as temp:
                publish(build, existing.get(tag), candidate if key == staged else None, Path(temp))
        except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as exc:
            print(f"Archive failed for {key}: {exc}", flush=True)
            failed.append(key)
    if failed:
        raise RuntimeError(f'{len(failed)} package(s) missing or invalid')


if __name__ == '__main__':
    if os.environ['GITHUB_REPOSITORY'] != REPO or os.environ['GITHUB_REF'] != 'refs/heads/main':
        raise SystemExit('expected the main registry workflow')
    reconcile(Path('catalog/index.json'), Path('archive/verified.deb'))
