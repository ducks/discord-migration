"""Measure CLI grouping and the production engine's long-conversation context path."""
import argparse
import json
from pathlib import Path
from benchmark import measured

ROOT = Path(__file__).resolve().parents[1]
if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--reuse-generated', type=Path, required=True)
    parser.add_argument('--volumes', default='1000,10000,100000')
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    results = []
    for count in map(int, args.volumes.split(',')):
        for phase in ('channels', 'conversation'):
            output = args.output/str(count)/phase
            output.mkdir(parents=True)
            source = args.reuse_generated/str(count)/'archive.json'
            if phase == 'channels':
                command = [ROOT/'target/release/discord-migration', 'group', '--archive', source,
                           '--config', ROOT/'fixtures/grouping/mini.toml', '--records', output/'unused-records', '--output', output/'plan.jsonl',
                           '--report', output/'report.json']
            else:
                command = [ROOT/'target/release/examples/bounded_grouping', source, output]
            result = measured(command, output, phase, 1800)
            result.update(records_per_family=count, phase=phase, live_model_calls=0)
            results.append(result)
            (args.output/'measurements.json').write_text(json.dumps(results, indent=2)+'\n')
            print(json.dumps(result), flush=True)
            if result['exit_code'] != 0:
                raise RuntimeError(f'{phase} failed; see {output}/{phase}.stderr')
