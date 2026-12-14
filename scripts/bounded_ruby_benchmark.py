"""Measure Ruby bundle parsing, validation and streaming serialization."""
import argparse
import json
from pathlib import Path
from benchmark import measured
ROOT=Path(__file__).resolve().parents[1]
if __name__=='__main__':
    parser=argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--reuse-bundles',type=Path,required=True)
    args=parser.parse_args()
    args.output.mkdir(mode=0o700,parents=True,exist_ok=False)
    results=[]
    for count in (1000,10000,100000):
        result=measured(['ruby','--disable-gems',ROOT/'scripts/bounded_ruby_bundle.rb',args.reuse_bundles/str(count)/'bundle'],args.output,str(count),1200)
        result['records_per_family']=count
        results.append(result)
        (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
        print(json.dumps(result),flush=True)
        if result['exit_code']:
            raise RuntimeError('Ruby bundle qualification failed')
