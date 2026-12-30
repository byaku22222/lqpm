"""Prepare and verify an atomic catalog update."""

import argparse
from datetime import date, timedelta
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
from urllib.parse import urlsplit


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def due(receipt, index, today):
    if not receipt.exists():
        return True
    audit = json.loads(receipt.read_text())
    age = today - date.fromisoformat(audit['date'])
    return audit['index'] != digest(index) or age < timedelta() or age >= timedelta(days=28)


def records(index):
    data = json.loads(index.read_text())
    builds = {b['sha256']: b for b in data['builds']}
    if data['schema'] != 1 or not builds or len(builds) != len(data['builds']):
        raise ValueError('invalid catalog')
    return builds


def validate_change(base, candidate):
    index = candidate / 'index.json'
    old, new = records(base / 'index.json'), records(index)
    audit = json.loads((candidate / 'audit.json').read_text())
    if audit['index'] != digest(index) or audit['package'] not in new:
        raise ValueError('audit does not describe this catalog')
    checked = audit['package']
    if not old.keys() <= new.keys() or (new.keys() - old.keys()) - {checked}:
        raise ValueError('unexpected catalog delta')
    for key, build in old.items():
        allowed = dict(build)
        if key == checked:
            allowed['source_url'] = new[key]['source_url']
        if allowed != new[key]:
            raise ValueError('published metadata changed')
    build = new[checked]
    if build['demo'] or build['arch'] != 'amd64' or not build['profiles'].get('native'):
        raise ValueError('unsupported build')
    url = urlsplit(build['source_url'])
    if (url.scheme != 'https' or url.netloc != 'qqdl.gtimg.cn'
            or not url.path.startswith('/qqfile/') or not url.path.endswith('.deb')
            or url.query or url.fragment):
        raise ValueError('invalid package source')
    if any(b['version'] == build['version'] and key != checked for key, b in new.items()):
        raise ValueError('conflicting build')


def prepare(base, candidate, indexer, refresh, today, keep_deb=False):
    candidate.mkdir(parents=True, exist_ok=True)
    index = candidate / 'index.json'
    index.write_bytes((base / 'index.json').read_bytes())
    cmd = [indexer, 'discover', '--output', index]
    if keep_deb:
        cmd += ['--keep-deb', candidate / 'verified.deb']
    recheck = refresh or due(base / 'audit.json', index, today)
    if recheck:
        cmd.append('--refresh')
    package = subprocess.check_output(cmd, text=True).strip()
    if not package:
        if recheck or digest(index) != digest(base / 'index.json'):
            raise ValueError('missing verification result')
        return False

    subprocess.run([indexer, 'check', index], check=True)
    receipt = candidate / 'audit.json'
    receipt.write_text(json.dumps({
        'date': today.isoformat(), 'package': package, 'index': digest(index)
    }, indent=2) + '\n')
    validate_change(base, candidate)
    return any(not (base / p.name).is_file() or digest(p) != digest(base / p.name)
               for p in (index, receipt))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode', choices=['prepare', 'verify'])
    parser.add_argument('--base', type=Path, default=Path('catalog'))
    parser.add_argument('--candidate', type=Path, default=Path('candidate'))
    parser.add_argument('--indexer', type=Path, default=Path('target/release/lqpm-indexer'))
    parser.add_argument('--refresh', action='store_true')
    parser.add_argument('--keep-deb', action='store_true')
    args = parser.parse_args()
    if args.mode == 'verify':
        validate_change(args.base, args.candidate)
    else:
        changed = prepare(args.base, args.candidate, args.indexer, args.refresh, date.today(), args.keep_deb)
        result = f'changed={str(changed).lower()}'
        print(result)
        if 'GITHUB_OUTPUT' in os.environ:
            with open(os.environ['GITHUB_OUTPUT'], 'a') as output:
                print(result, file=output)
