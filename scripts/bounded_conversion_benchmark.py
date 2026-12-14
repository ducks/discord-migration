"""Measure indexed conversion and semantic native preparation in separate processes."""
import argparse
import json
from pathlib import Path
import sys
from benchmark import measured

ROOT=Path(__file__).resolve().parents[1]
if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--reuse-bundles',type=Path,required=True)
    parser.add_argument('--volumes',default='1000,10000,100000')
    args=parser.parse_args()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    binary=ROOT/'target/release/discord-migration'
    results=[]
    for count in map(int,args.volumes.split(',')):
        output=args.output/str(count)
        output.mkdir()
        bundle=args.reuse_bundles/str(count)/'bundle'
        for phase,script,extra in [('convert','convert_intermediate.py',['--output',output/'converted']),('prepare','prepare_native.py',['--artifact',output/'converted','--output',output/'prepared'])]:
            command=[sys.executable,ROOT/'scripts'/script,'--bundle',bundle,'--validator',binary,*extra]
            result=measured(command,output,phase,1200)
            result.update(phase=phase,records_per_family=count)
            results.append(result)
            (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
            print(json.dumps(result),flush=True)
            if result['exit_code'] != 0:
                raise RuntimeError(f'{phase} failed; see {output}/{phase}.stderr')
