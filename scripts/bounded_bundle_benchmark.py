"""Measure approved bundle creation/validation using previously generated source families."""
import argparse
import json
import subprocess
from pathlib import Path
from benchmark import measured

ROOT=Path(__file__).resolve().parents[1]
if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--reuse-generated',type=Path,required=True)
    parser.add_argument('--volumes',default='1000,10000,100000')
    args=parser.parse_args()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    binary=ROOT/'target/release/discord-migration'
    fixture=ROOT/'target/release/examples/bounded_bundle_fixture'
    results=[]
    for count in map(int,args.volumes.split(',')):
        output=args.output/str(count)
        output.mkdir()
        archive=args.reuse_generated/str(count)/'archive.json'
        plan=output/'approved.jsonl'
        subprocess.run([fixture,archive,plan],check=True)
        for phase in ('bundle','validate-bundle'):
            command=[binary,'bundle','--archive',archive,'--plan',plan,'--objects',ROOT/'fixtures','--output',output/'bundle'] if phase=='bundle' else [binary,'validate-bundle','--bundle',output/'bundle']
            result=measured(command,output,phase,600)
            result.update(phase=phase,records_per_family=count)
            results.append(result)
            (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
            print(json.dumps(result),flush=True)
            if result["exit_code"] != 0:
                raise RuntimeError(f"{phase} failed; see {output}/{phase}.stderr")
