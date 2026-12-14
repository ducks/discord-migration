"""Run measured exports from two generated Discord history observations."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import threading
from benchmark import measured
from mock_discord import create_server
from synthetic_history import History, generate

ROOT = Path(__file__).resolve().parents[1]

def rehearse(output, binary, count, seed):
    output.mkdir(mode=0o700,parents=True,exist_ok=False)
    generation = generate(output/'source',count,seed)
    results = []
    for snapshot in ('before','after'):
        history = History(output/'source/history.sqlite',snapshot)
        server = create_server(history=history)
        worker = threading.Thread(target=server.serve_forever,daemon=True)
        worker.start()
        destination = output/snapshot
        try:
            stats = measured([binary,'export','--scope',output/'source/scope.toml','--archive',destination,'--mock-api',f'http://127.0.0.1:{server.server_port}/api/v10'],output,snapshot,120)
            requests = sum(server.request_counts.values())
            media_requests = server.media_requests
        finally:
            server.shutdown()
            server.server_close()
            worker.join()
        if stats['exit_code'] != 0:
            raise RuntimeError(f'{snapshot} export failed; inspect {output}/{snapshot}.stderr')
        result = json.loads((output/f'{snapshot}.stdout').read_text())
        with history.connect() as db:
            expected = sum(n for channel,n in db.execute('SELECT channel,count(*) FROM messages WHERE snapshot=? GROUP BY channel',(snapshot,)) if channel not in history.denied)
        if result['messages'] != expected:
            raise RuntimeError(f'{snapshot} source accounting mismatch')
        validation = measured([binary,'validate','--archive',destination/'archive.json','--objects',destination],output,snapshot+'-validate',120)
        if validation['exit_code'] != 0:
            raise RuntimeError(f'{snapshot} object validation failed')
        results.append({'snapshot':snapshot,'messages':expected,'api_requests':requests,'media_requests':media_requests,'metadata_bytes':(destination/'archive.json').stat().st_size,'archive_disk_bytes':sum(p.stat().st_size for p in destination.rglob('*') if p.is_file()),'export':stats,'validate_objects':validation})
    report = {'synthetic':True,'generation':generation,'model_calls':0,'inference_cost_usd':0,'results':results,'limits':'Measures local generated source export and integrity checks only. No network latency, real Discord permissions, human review or Discourse import capacity claim. Export streams message metadata; validation still materializes the archive.'}
    (output/'rehearsal.json').write_text(json.dumps(report,indent=2)+'\n')
    print(json.dumps(report,indent=2))

if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--messages',type=int,default=10000)
    parser.add_argument('--seed',type=int,default=1)
    parser.add_argument('--binary',type=Path,default=ROOT/'target/release/discord-migration')
    args = parser.parse_args()
    rehearse(args.output.resolve(),args.binary.resolve(),args.messages,args.seed)
