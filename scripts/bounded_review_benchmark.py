"""Measure review in separate processes while source families and journal history grow."""
import argparse
import json
import subprocess
import time
import urllib.parse
import urllib.request
from pathlib import Path


def peak_kib(pid):
    for line in Path(f'/proc/{pid}/status').read_text().splitlines():
        if line.startswith('VmHWM:'):
            return int(line.split()[1])
    raise RuntimeError('process high-water RSS unavailable')


def run(binary, source, plan, output, edits):
    output.mkdir(mode=0o700, parents=True)
    command = [str(binary), 'review', '--archive', str(source), '--plan', str(plan),
               '--journal', str(output/'journal'), '--port', '0']
    measurements = []
    expected = None
    for restart in (False, True):
        started = time.monotonic()
        with (output/('restart.log' if restart else 'review.log')).open('w') as log:
            proc = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=log, text=True)
            try:
                url = proc.stdout.readline().strip()
                if not url.startswith('http://127.0.0.1:'):
                    raise RuntimeError(f'review did not start; see {log.name}')
                address = urllib.parse.urlsplit(url)
                origin = f'{address.scheme}://{address.netloc}'
                token = urllib.parse.parse_qs(address.fragment)['token'][0]
                def request(path, body=None):
                    headers = {'Authorization': 'Bearer '+token, 'Origin': origin,
                               'Content-Type': 'application/json'}
                    data = None if body is None else json.dumps(body).encode()
                    req = urllib.request.Request(origin+path, data=data, headers=headers)
                    with urllib.request.urlopen(req, timeout=600) as response:
                        return json.load(response)
                state = request('/api/state')
                if restart:
                    assert (state['revision'], state['hash']) == expected
                else:
                    topic = state['topics'][0]['id']
                    revision = state['revision']
                    for index in range(edits):
                        result = request('/api/action', {'revision': revision, 'action': {
                            'type': 'rename', 'topic_id': topic, 'title': f'Bounded review {index}'}})
                        revision = result['revision']
                    request('/api/action', {'revision': revision, 'action': {'type': 'undo'}})
                    request('/api/messages?'+urllib.parse.urlencode({'topic':topic,'offset':0}))
                    request('/api/mappings?offset=0')
                    state = request('/api/state')
                    expected = (state['revision'],state['hash'])
                measurements.append({'phase':'restart' if restart else 'edit-and-undo',
                                     'seconds':round(time.monotonic()-started,3),
                                     'peak_rss_kib':peak_kib(proc.pid)})
            finally:
                proc.terminate()
                proc.wait(timeout=10)
                proc.stdout.close()
    return {'measurements':measurements,'journal_bytes':sum(p.stat().st_size for p in (output/'journal').iterdir() if p.is_file())}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary',type=Path,default=Path('target/release/discord-migration'))
    parser.add_argument('--reuse-generated',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--cases',default='1000:8,10000:16,100000:32')
    args = parser.parse_args()
    args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
    results = []
    for case in args.cases.split(','):
        count, edits = map(int,case.split(':'))
        source = args.reuse_generated/str(count)
        result = run(args.binary.resolve(),(source/'archive.json').resolve(),(source/'plan.jsonl').resolve(),args.output/str(count),edits)
        result.update(records_per_family=count,edits=edits)
        results.append(result)
        (args.output/'measurements.json').write_text(json.dumps(results,indent=2)+'\n')
        print(json.dumps(result),flush=True)
