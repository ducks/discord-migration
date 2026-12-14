"""Synthetic-only HTTP export, review approval and portable bundle rehearsal."""
import argparse
import json
import os
from pathlib import Path
import selectors
import subprocess
import threading
import shutil
import signal
import time
from urllib.parse import urlsplit, parse_qs
from urllib.request import Request, urlopen
from mock_discord import create_server

ROOT = Path(__file__).resolve().parents[1]

def replay(output, binary, history=None, measure=False, destination="topics"):
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    server = create_server(history=history)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    measurements = []
    excluded_messages = []
    def cli(*args):
        if measure:
            from benchmark import measured
            name = 'phase-'+str(len(measurements))+'-'+args[0]
            result = measured([binary, *args], output, name, 600)
            measurements.append({'phase':args[0], **result})
            if result['exit_code']:
                raise RuntimeError((output/(name+'.stderr')).read_text())
            return (output/(name+'.stdout')).read_text()
        result = subprocess.run([str(binary), *map(str, args)], capture_output=True, text=True, timeout=60)
        if result.returncode:
            raise RuntimeError(result.stderr)
        return result.stdout
    try:
        scope = output / 'scope.toml'
        scope.write_text('guild_id = "1"\nchannel_ids = ["10", "11", "12"]\n')
        cli('export', '--scope', scope, '--archive', output/'archive', '--mock-api', f'http://127.0.0.1:{server.server_port}/api/v10')
        request_count = len(server.requests)
    finally:
        server.shutdown()
        server.server_close()
        worker.join()
    source = output/'archive/archive.json'
    archive = json.loads(source.read_text())
    plan = output/'draft.jsonl'
    cli('plan', '--archive', source, '--output', plan, '--destination', destination)
    with (output/'review.log').open('w') as log:
        command = [str(binary), 'review', '--archive', str(source), '--plan', str(plan), '--journal', str(output/'journal'), '--port', '0']
        if measure:
            command = [shutil.which('time'), '-f', '%M', '-o', str(output/'review.rss'), *command]
        started = time.monotonic()
        process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=log, text=True, start_new_session=True)
        state = {}
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(process.stdout, selectors.EVENT_READ)
                if not selector.select(120):
                    raise RuntimeError('review server startup timeout')
            address = urlsplit(process.stdout.readline().strip())
            origin = f'{address.scheme}://{address.netloc}'
            token = parse_qs(address.fragment)['token'][0]
            def request(path, body=None, revision=None):
                headers = {'Authorization': f'Bearer {token}', 'Origin': origin, 'Content-Type': 'application/json'}
                if revision is not None:
                    headers['X-Plan-Revision'] = str(revision)
                req = Request(origin+path, data=None if body is None else json.dumps(body).encode(), headers=headers)
                with urlopen(req, timeout=120) as response:
                    return json.load(response)
            def action(kind, **values):
                revision = request('/api/state')['revision']
                return request('/api/action', {'revision':revision, 'action':{'type':kind, **values}})
            for identifier, channel in archive['channels'].items():
                # These are fixed synthetic fixture permissions, never inferred live mappings.
                target = identifier
                if destination == 'chat' and channel['kind'] == 'thread':
                    target = channel['parent_id']
                    if channel['audience'] != archive['channels'][target]['audience']:
                        ids = [id for id, message in archive['messages'].items() if message['channel_id'] == identifier]
                        if ids:
                            action('exclude', message_ids=ids, reason='Synthetic chat rehearsal: private thread cannot share parent audience')
                            excluded_messages.extend(ids)
                        continue
                action('map_category', source_id=identifier, category={'target_key':target, 'name':archive['channels'][target]['name'], 'audience':channel['audience'], 'target_group_ids':[3], 'public':False})
            for identifier in archive['authors']:
                action('map_identity', source_id=identifier, identity={'kind':'placeholder', 'username':f'replay_{identifier}'})
            if destination == 'topics':
                # Synthetic load runs explicitly split oversized topics through the same
                # review action as an operator; size failures are never acknowledged away.
                with plan.open() as draft:
                    for line in draft:
                        record = json.loads(line)
                        if record['type'] == 'topic':
                            ids = record['value']['message_ids']
                            for offset in range(10000, len(ids), 10000):
                                action('move', message_ids=ids[offset:offset+10000], target_topic_id=None)
                state = request('/api/state')
                for offset in range(0,state['total'],50):
                    for topic in request(f'/api/state?offset={offset}')['topics']:
                        action('confirm_topic', topic_id=topic['id'])
            while True:
                state = request('/api/state')
                if not state['issues']:
                    break
                for issue in state['issues']:
                    action('acknowledge', issue=issue, reason='Synthetic fixture deliberately includes inaccessible scope; reviewed in replay test')
            action('approve', target_id='http://test.localhost', reviewer='synthetic-replay')
            state = request('/api/state')
            approved = request('/api/export', {}, revision=state['revision'])['path']
        finally:
            # GNU time ignores SIGINT while its child runs, allowing it to write RSS.
            os.killpg(process.pid, signal.SIGINT if measure else signal.SIGTERM)
            process.wait(timeout=10)
            process.stdout.close()
            if measure:
                measurements.append({'phase':'review', 'elapsed_seconds':round(time.monotonic()-started,3), 'peak_rss_kib':int((output/'review.rss').read_text().splitlines()[-1]), 'revisions':state.get('revision')})
    cli('bundle', '--archive', source, '--plan', approved, '--objects', output/'archive', '--output', output/'bundle')
    result = {'measurements':measurements, 'synthetic':True, 'destination':destination, 'excluded_messages':excluded_messages, 'source_messages':len(archive['messages']), 'api_requests':request_count, 'model_calls':0, 'bundle':str(output/'bundle')}
    (output/'replay.json').write_text(json.dumps(result, indent=2)+'\n')
    print(json.dumps(result))

if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--binary', type=Path, default=ROOT/'target/debug/discord-migration')
    parser.add_argument('--measure', action='store_true')
    parser.add_argument('--history', type=Path, help='Generated history.sqlite, before snapshot only')
    parser.add_argument('--destination', choices=['topics','chat'], default='topics')
    args = parser.parse_args()
    from synthetic_history import History
    replay(args.output.resolve(), args.binary.resolve(), History(args.history) if args.history else None, args.measure, args.destination)
