"""Measure metadata validation/planning only, using generated synthetic messages."""
import argparse
import copy
import json
import os
from pathlib import Path
import subprocess
import shutil
import signal
import time

ROOT = Path(__file__).resolve().parents[1]

def measured(args, directory, name, timeout):
    start = time.monotonic()
    with (directory/f'{name}.stdout').open('w') as out, (directory/f'{name}.stderr').open('w') as err:
        rss_file = directory/f'{name}.rss'
        timer = shutil.which('time')
        if timer is None:
            raise RuntimeError('GNU time is required; use the project nix-shell')
        process = subprocess.Popen([timer, '-f', '%M', '-o', str(rss_file), *map(str, args)], stdout=out, stderr=err, start_new_session=True)
        timed_out = False
        while True:
            pid, status, usage = os.wait4(process.pid, os.WNOHANG)
            if pid:
                break
            if time.monotonic()-start > timeout:
                os.killpg(process.pid, signal.SIGKILL)
                _, status, usage = os.wait4(process.pid, 0)
                timed_out = True
                break
            time.sleep(0.02)
        process.returncode = os.waitstatus_to_exitcode(status)
    return {'elapsed_seconds':round(time.monotonic()-start, 3), 'peak_rss_kib':None if timed_out else int(rss_file.read_text().splitlines()[-1]), 'exit_code':process.returncode, 'timed_out':timed_out}

def benchmark(output, binary, volumes, timeout):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    results = []
    for count in volumes:
        folder = output/str(count)
        folder.mkdir()
        archive = json.loads((ROOT/'fixtures/archive.json').read_text())
        template = copy.deepcopy(next(iter(archive['messages'].values())))
        template.update(channel_id='10', reply_to=None, attachment_ids=[], content={'state':'available','value':'Synthetic planning benchmark message. '*8})
        archive['attachments'] = {}
        archive['checkpoints'] = {}
        archive['messages'] = {str(1000000+i):dict(template, id=str(1000000+i)) for i in range(count)}
        source = folder/'archive.json'
        source.write_text(json.dumps(archive))
        del archive
        validation = measured([binary,'validate','--archive',source], folder,'validate',timeout)
        planning = measured([binary,'plan','--archive',source,'--output',folder/'plan.jsonl'], folder,'plan',timeout)
        results.append({'messages':count,'source_metadata_bytes':source.stat().st_size,'disk_bytes':sum(p.stat().st_size for p in folder.iterdir()),'media_bytes':0,'api_requests':0,'model_calls':0,'inference_cost_usd':0,'validate':validation,'plan':planning})
    report = {'scope':'Synthetic metadata validation and deterministic planning only; excludes HTTP export, review journals, media and target import. Linux GNU time peak RSS per CLI process; excludes fixture-generator memory. Not a whole-pipeline capacity claim.', 'memory_gate':'phase-only measurements; whole-pipeline qualification is recorded in spec015', 'results':results}
    (output/'benchmark.json').write_text(json.dumps(report,indent=2)+'\n')
    print(json.dumps(report,indent=2))

if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--binary',type=Path,default=ROOT/'target/release/discord-migration')
    parser.add_argument('--volumes',type=int,nargs='+',default=[1000,10000,100000])
    parser.add_argument('--timeout',type=float,default=60)
    args = parser.parse_args()
    if any(n <= 0 for n in args.volumes) or args.timeout <= 0:
        parser.error('volumes and timeout must be positive')
    benchmark(args.output.resolve(),args.binary.resolve(),args.volumes,args.timeout)
