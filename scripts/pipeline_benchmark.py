"""Measure a synthetic source-to-target migration, including review and retry."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from benchmark import measured
from synthetic_history import generate

ROOT = Path(__file__).resolve().parents[1]


def benchmark(output, binary, count, agent, dv):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    generation = generate(output/'source', count, 3)
    def run(*args, log=None):
        if log:
            with (output/log).open('w') as file:
                subprocess.run(list(map(str,args)), cwd=ROOT, stdout=file, stderr=subprocess.STDOUT, check=True)
        else:
            return subprocess.check_output(list(map(str,args)), cwd=ROOT, text=True)
    run('python3', ROOT/'scripts/replay.py', '--output', output/'replay', '--history', output/'source/history.sqlite', '--binary', binary, '--measure', log='replay.log')
    replay = json.loads((output/'replay/replay.json').read_text())
    conversion = measured(['python3', ROOT/'scripts/convert_intermediate.py', '--bundle', output/'replay/bundle', '--output', output/'converted', '--validator', binary], output, 'conversion', 600)
    if conversion['exit_code']:
        raise RuntimeError('conversion failed; inspect conversion.stderr')
    remote = '/tmp/'+output.name
    run(dv, 'run', '--name', agent, '--', 'mkdir', '-p', remote)
    run(dv, 'copy', ROOT/'importer', agent+':'+remote+'/importer')
    run(dv, 'copy', output/'replay/bundle', agent+':'+remote+'/bundle')
    run(dv, 'copy', shutil.which('minio'), agent+':/tmp/discord-migration-minio')
    run(dv, 'run', '--name', agent, '--', 'env', 'LOAD_PLUGINS=1',
        'DISCORD_MIGRATION_PACKAGE_BUNDLE='+remote+'/bundle',
        'DISCORD_MIGRATION_PACKAGE_REPORT='+remote+'/report.json',
        'DISCORD_MIGRATION_EXPECTED_MESSAGES='+str(replay['source_messages']),
        'bundle', 'exec', 'rspec', remote+'/importer/package_spec.rb', log='target.log')
    target = json.loads(run(dv, 'run', '--name', agent, '--', 'cat', remote+'/report.json'))
    result = {'synthetic': True, 'generated': generation, 'phases': replay['measurements'],
              'conversion': conversion, 'target_apply_verify_retry': target,
              'local_disk_bytes': sum(path.stat().st_size for path in output.rglob('*') if path.is_file()),
              'model_calls': 0,
              'limits': 'Serial local HTTP fixture; no live Discord latency. CLI peak RSS excludes driver memory. Target peak includes Rails, excludes PostgreSQL/MinIO processes. Metadata planning/review/import are still proportional to source size.'}
    (output/'pipeline.json').write_text(json.dumps(result,indent=2)+'\n')
    print(json.dumps(result,indent=2))


if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--messages', type=int, default=1000)
    parser.add_argument('--binary', type=Path, default=ROOT/'target/release/discord-migration')
    parser.add_argument('--agent', default='discord-migration-test')
    parser.add_argument('--dv', type=Path, default=Path.home()/'discourse/dv/dv')
    args = parser.parse_args()
    if not 1 <= args.messages <= 100000:
        parser.error('--messages must be between 1 and 100000')
    benchmark(args.output.resolve(), args.binary.resolve(), args.messages, args.agent, args.dv)
