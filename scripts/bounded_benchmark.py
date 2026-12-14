"""Grow every archive entity family without materializing the generated archive."""
import argparse
import copy
import json
import os
import subprocess
from pathlib import Path
from benchmark import measured

ROOT = Path(__file__).resolve().parents[1]


def generate(path, count, single_topic=False):
    fixture = json.loads((ROOT/'fixtures/archive.json').read_text())
    def write_map(file, records):
        file.write('{')
        first = True
        for key, value in records:
            if not first:
                file.write(',')
            first = False
            file.write(json.dumps(key)+':')
            json.dump(value, file, ensure_ascii=False, separators=(',', ':'))
        file.write('}')

    def entities(kind):
        source = next(iter(fixture[kind].values()))
        for index in range(count):
            value = copy.deepcopy(source)
            identifier = str(1000000+index)
            value['id'] = identifier
            if kind == 'channels':
                value.update(kind='text', parent_id=None)
            if kind == 'messages':
                value.update(channel_id='1000000' if single_topic else identifier, author_id=identifier,
                             attachment_ids=[identifier], reply_to=None)
            yield identifier, value

    with path.open('x') as file:
        file.write('{"manifest":{')
        for key, value in fixture['manifest'].items():
            if key not in ('scope', 'access_observations'):
                file.write(json.dumps(key)+':'+json.dumps(value)+',')
        file.write('"scope":')
        write_map(file, ((str(1000000+i), {'state':'complete', 'reason':None}) for i in range(count)))
        file.write(',"access_observations":[')
        for index in range(count):
            if index:
                file.write(',')
            json.dump('Synthetic access observation '+str(index), file)
        file.write(']}')
        for kind in ('channels', 'authors', 'messages', 'attachments'):
            file.write(','+json.dumps(kind)+':')
            write_map(file, entities(kind))
        for kind in ('raw_pages', 'checkpoints'):
            file.write(','+json.dumps(kind)+':')
            json.dump(fixture[kind], file)
        file.write('}')


def benchmark(output, binary, volumes, phases, single_topic, reuse_generated=None):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    rows = []
    for count in volumes:
        folder = output/str(count)
        folder.mkdir()
        source = (reuse_generated/str(count)/'archive.json') if reuse_generated else folder/'archive.json'
        if not reuse_generated:
            generate(source, count, single_topic)
        for phase in phases:
            command = [binary, 'validate' if phase=='validate-plan' else phase, '--archive', source]
            if phase == 'plan':
                command += ['--output', folder/'plan.jsonl']
            if phase == 'validate-plan':
                plan = folder/'plan.jsonl'
                if not plan.exists() and reuse_generated:
                    previous = reuse_generated/str(count)/'plan.jsonl'
                    if previous.exists():
                        plan = previous
                if not plan.exists():
                    subprocess.run([str(binary),'plan','--archive',str(source),'--output',str(plan)], check=True, stdout=subprocess.DEVNULL)
                command += ['--plan', plan]
            result = measured(command, folder, phase, 1200)
            if result['exit_code']:
                raise RuntimeError(f'{phase} failed for {count}; see {folder}')
            rows.append({'phase':phase, 'records_per_family':count, 'source_bytes':source.stat().st_size, **result})
    result = {'synthetic':True, 'single_topic':single_topic, 'reused_generated_inputs':str(reuse_generated) if reuse_generated else None, 'measurements':rows,
              'limits':'Each volume grows channels, authors, messages, attachments, scope and access observations together. Separate process RSS excludes the streaming fixture generator. Does not qualify review, conversion, target loading or maximum-size records.'}
    (output/'measurements.json').write_text(json.dumps(result, indent=2)+'\n')
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, default=ROOT/'target/release/discord-migration')
    parser.add_argument('--volumes', type=int, nargs='+', default=[1000,10000,100000])
    parser.add_argument('--phases', choices=['validate','inspect','plan','validate-plan'], nargs='+', default=['validate','inspect','plan','validate-plan'])
    parser.add_argument('--single-topic', action='store_true')
    parser.add_argument('--reuse-generated', type=Path, help='Reuse archives/plans from an earlier generated benchmark directory without rewriting them')
    args = parser.parse_args()
    if any(n <= 0 for n in args.volumes):
        parser.error('volumes must be positive')
    benchmark(args.output.resolve(), args.binary.resolve(), args.volumes, args.phases, args.single_topic, args.reuse_generated.resolve() if args.reuse_generated else None)
