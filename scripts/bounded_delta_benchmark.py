"""Measure report-only delta comparison, reusing approved bounded bundle fixtures."""
import argparse
import json
from pathlib import Path
from benchmark import measured

ROOT = Path(__file__).resolve().parents[1]
if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--reuse-bundles', type=Path, required=True)
    parser.add_argument('--volumes', default='1000,10000,100000')
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    results = []
    for count in map(int, args.volumes.split(',')):
        output = args.output/str(count)
        output.mkdir()
        source = args.reuse_bundles/str(count)
        archive = source/'bundle/archive.json'
        result = measured([ROOT/'target/release/discord-migration', 'delta',
                           '--before', archive, '--after', archive,
                           '--plan', source/'approved.jsonl', '--output', output/'report.json'],
                          output, 'delta', 1800)
        result['records_per_family'] = count
        results.append(result)
        (args.output/'measurements.json').write_text(json.dumps(results, indent=2)+'\n')
        print(json.dumps(result), flush=True)
        if result['exit_code'] != 0:
            raise RuntimeError(f'delta failed; see {output}/delta.stderr')
