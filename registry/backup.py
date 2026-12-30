"""Reconcile published amd64 DEBs with GitHub Releases."""

from hashlib import sha256
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from urllib.parse import urlsplit

from registry.maintain import records


REPO = 'byaku22222/lqpm'
MARKER = '<!-- lqpm:deb:v1 -->'


def names(build):
    version, digest = build['version'], build['sha256']
    url = urlsplit(build['source_url'])
    if (build['demo'] is not False or build['arch'] != 'amd64'
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+-[0-9]+', version)
            or not re.fullmatch(r'[a-f0-9]{64}', digest)
            or not 0 < build['size'] <= 1 << 30
            or url.scheme != 'https' or url.netloc != 'qqdl.gtimg.cn'
            or not re.fullmatch(r'/qqfile/[a-zA-Z0-9._/-]+\.deb', url.path)
            or url.query or url.fragment):
        raise ValueError('unsupported catalog entry')
    return f'linuxqq-{version}-amd64-{digest[:12]}', f'linuxqq_{version}_amd64.deb'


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


def recover(build, path):
    # A mirror may recover an already pinned digest, never introduce a build.
    version = build['version']
    mirror = (f'https://github.com/soloxiaoye2022/QQ-Linux/releases/download/'
              f'{version}/QQ-{version}-amd64.deb')
    for url in (build['source_url'], mirror):
        cmd = ['curl', '-q', '--fail', '--silent', '--show-error', '--proto', '=https',
               '--connect-timeout', '15', '--max-time', '120', '--max-filesize',
               str(build['size']), '--output', str(path)]
        if url == mirror:
            cmd += ['--location', '--max-redirs', '3', '--proto-redir', '=https',
                    '--retry', '2', '--retry-all-errors', '--retry-max-time', '180']
        if subprocess.run([*cmd, url]).returncode:
            continue
        try:
            verify(path, build)
        except ValueError:
            if url == mirror:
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


def verified_asset(release, build):
    tag, filename = names(build)
    if (release['tag_name'] != tag or not (release.get('body') or '').startswith(MARKER)
            or release['author']['login'] != 'github-actions[bot]'):
        raise ValueError(f'not a managed release: {tag}')
    if not release['assets']:
        return False
    asset, = release['assets']
    if (asset['name'] != filename or asset['state'] != 'uploaded'
            or asset['size'] != build['size']
            or asset.get('digest') != 'sha256:' + build['sha256']):
        raise ValueError(f'conflicting release asset: {tag}')
    return True


def publish(build, release, staged, root):
    tag, filename = names(build)
    if not release or not verified_asset(release, build):
        path = root / filename
        if staged is not None:
            shutil.copyfile(staged, path)
            verify(path, build)
            origin = build['source_url']
        else:
            origin = recover(build, path)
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
            if verified_asset(release, build):
                raise ValueError(f'asset appeared during archival: {tag}')
        subprocess.run(['gh', 'release', 'upload', tag, str(path), '--repo', REPO], check=True)
        release = api(f"/{release['id']}")
        if not verified_asset(release, build):
            raise ValueError(f'missing uploaded asset: {tag}')
    if release['draft']:
        release = api(f"/{release['id']}", method='PATCH',
                      payload={'draft': False, 'make_latest': 'false'})
        if release['draft'] or not verified_asset(release, build):
            raise ValueError(f'release not published: {tag}')
    print(f"Verified {tag}: {release['assets'][0]['browser_download_url']}", flush=True)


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
