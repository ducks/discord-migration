"""Build a local, allowlisted release candidate. Never tag or publish."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import platform
import re
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
INCLUDED = {'Cargo.toml', 'Cargo.lock', 'shell.nix', 'nixpkgs.nix', 'Makefile', 'README.md', '.gitignore'}
DIRECTORIES = {'src', 'examples', 'web', 'importer', 'schemas', 'specs', 'docs', 'fixtures', 'scripts', 'tests', 'vendor'}

def run(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()

def package(destination, date):
    if not re.fullmatch(r'\d{8}', date):
        raise ValueError('release date must be YYYYMMDD')
    if run('git', 'status', '--porcelain', '--untracked-files=all'):
        raise RuntimeError('packaging requires a clean committed checkout')
    revision = run('git', 'rev-parse', 'HEAD')
    epoch = int(run('git', 'show', '-s', '--format=%ct', 'HEAD'))
    subprocess.run(['cargo', 'build', '--release', '--locked', '--offline'], cwd=ROOT, check=True)
    name = f'discord-migration-{date}-{platform.machine()}-{platform.system().lower()}'
    destination.mkdir(parents=True, exist_ok=True)
    output = destination / f'{name}.tar.gz'
    if output.exists() or output.with_suffix('.sha256').exists():
        raise RuntimeError('package already exists; choose a new output directory')
    files = run('git', 'ls-files', '-z').rstrip('\0').split('\0')
    payload = {}
    for filename in files:
        path = Path(filename)
        if filename in INCLUDED or path.parts[0] in DIRECTORIES:
            source = ROOT/path
            if source.is_symlink() or not source.is_file():
                raise RuntimeError(f'non-regular package input: {filename}')
            payload['source/'+filename] = source.read_bytes()
    payload['bin/discord-migration'] = (ROOT/'target/release/discord-migration').read_bytes()
    version = tomllib.loads((ROOT/'Cargo.toml').read_text())['package']['version']
    payload['manifest.json'] = (json.dumps({'date':date, 'version':version, 'source_revision':revision, 'schema_version':1, 'discourse_minimum_version':'2026.11.0-latest', 'intermediate_schema_revision':json.loads((ROOT/'vendor/discourse/schema.json').read_text())['revision'], 'rustc':run('rustc','--version'), 'status':'local candidate; live-source and production-provider restore gates remain open', 'runtime':'Built in Nix; requires referenced Nix store runtime paths on the target. Not a portable static binary.'}, indent=2)+'\n').encode()
    payload['SHA256SUMS'] = ''.join(f'{hashlib.sha256(data).hexdigest()}  {filename}\n' for filename,data in sorted(payload.items())).encode()
    # Fix metadata and gzip time so rebuilding identical inputs yields identical archives.
    import gzip
    with output.open('xb') as raw:
        with gzip.GzipFile(filename='', mode='wb', fileobj=raw, mtime=epoch) as compressed:
            with tarfile.open(fileobj=compressed, mode='w') as archive:
                for filename, data in sorted(payload.items()):
                    info = tarfile.TarInfo(name+'/'+filename)
                    info.size = len(data)
                    info.mtime = epoch
                    info.mode = 0o755 if filename == 'bin/discord-migration' else 0o644
                    archive.addfile(info, io.BytesIO(data))
    checksum = hashlib.sha256(output.read_bytes()).hexdigest()
    output.with_suffix('.sha256').write_text(f'{checksum}  {output.name}\n')
    verify(output)
    print(output)

def verify(path):
    with tarfile.open(path) as archive:
        members = archive.getmembers()
        roots = {m.name.split('/')[0] for m in members}
        if len(roots) != 1 or len({m.name for m in members}) != len(members):
            raise ValueError('invalid package roots or duplicate members')
        root = roots.pop()
        for member in members:
            if not member.isfile() or '..' in Path(member.name).parts or member.name.startswith('/'):
                raise ValueError('unsafe package member')
        sums = archive.extractfile(root+'/SHA256SUMS').read().decode().splitlines()
        expected = {}
        for line in sums:
            digest, filename = line.split('  ', 1)
            expected[root+'/'+filename] = digest
        if set(expected) != {m.name for m in members} - {root+'/SHA256SUMS'}:
            raise ValueError('checksum coverage mismatch')
        for name, digest in expected.items():
            if hashlib.sha256(archive.extractfile(name).read()).hexdigest() != digest:
                raise ValueError(f'checksum mismatch: {name}')

if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--date')
    parser.add_argument('--output', type=Path, default=ROOT/'artifacts/packages')
    parser.add_argument('--verify', type=Path)
    args = parser.parse_args()
    if args.verify:
        verify(args.verify)
    elif args.date:
        package(args.output, args.date)
    else:
        parser.error('--date or --verify is required')
