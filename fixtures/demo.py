from pathlib import Path
from subprocess import run
from tempfile import TemporaryDirectory

from make_deb import build_deb

indexer = Path('target/debug/lqpm-indexer')
output = Path('web/public/api/v1/index.json')
with TemporaryDirectory() as tmp:
    index = Path(tmp) / 'index.json'
    deb = Path(tmp) / 'demo.deb'
    for version in ('3.2.35-54395', '3.2.36-55723'):
        deb.write_bytes(build_deb(version))
        run([indexer, 'add', deb, '--output', index, '--demo'], check=True)
    run([indexer, 'check', index], check=True)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(index.read_bytes())
