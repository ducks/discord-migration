"""Copy the clean pinned upstream reader/resolver runtime for a target loader."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def prepare(core, output):
    pin = json.loads((ROOT/'vendor/discourse/schema.json').read_text())['revision']
    revision = subprocess.check_output(['git','-C',str(core),'rev-parse','HEAD'],text=True).strip()
    dirty = subprocess.check_output(['git','-C',str(core),'status','--porcelain','--','migrations'],text=True)
    if revision != pin or dirty:
        raise ValueError('native runtime requires the clean pinned Discourse checkout')
    output.mkdir(mode=0o700,parents=True,exist_ok=False)
    files = subprocess.check_output(['git','-C',str(core),'ls-files','-z','--','migrations/core'],text=True).rstrip('\0').split('\0')
    for relative in files:
        source = core/relative
        if source.is_symlink() or not source.is_file():
            raise ValueError('native runtime source must contain regular tracked files')
        target = output/Path(relative).relative_to('migrations')
        target.parent.mkdir(parents=True,exist_ok=True)
        shutil.copyfile(source,target)
    (output/'importer').mkdir()
    for name in ['tag_link_path','name_resolver','placeholder_linkages','placeholder_resolver']:
        shutil.copyfile(core/f'migrations/importer/lib/migrations/importer/{name}.rb',output/f'importer/{name}.rb')
    shutil.copyfile(ROOT/'vendor/discourse/LICENSE.txt',output/'LICENSE')
    manifest = {'revision':pin,'files':{str(p.relative_to(output)):hashlib.sha256(p.read_bytes()).hexdigest() for p in sorted(output.rglob('*')) if p.is_file()}}
    (output/'runtime.json').write_text(json.dumps(manifest,indent=2)+'\n')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--core',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args = parser.parse_args()
    prepare(args.core,args.output)
