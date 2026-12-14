import copy
from datetime import datetime, timezone
from email.parser import BytesParser
from email.policy import default
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT/'scripts'))
import mock_discord
import seed_grouping as grouping


class GroupingSeedTests(unittest.TestCase):
    def server(self):
        fixture = json.loads((ROOT/'fixtures/discord/guild.json').read_text())
        message_template = copy.deepcopy(fixture['messages'][0])
        thread_template = copy.deepcopy(fixture['threads'][0])
        fixture['channels'], fixture['threads'], fixture['messages'] = [], [], []
        uploads = {}
        server = mock_discord.create_server(fixture=fixture, media_data=lambda key: uploads[key])
        base = server.RequestHandlerClass
        server.writes = []
        server.counter = 1000
        hooks = {}

        def now():
            return datetime.now(timezone.utc).isoformat()

        class Handler(base):
            def do_GET(self):
                if self.path == '/api/v10/guilds/1':
                    self.respond(200, {'id': '1', 'name': 'Test guild'})
                else:
                    super().do_GET()

            def do_POST(self):
                self.mutate()

            def do_PATCH(self):
                self.mutate()

            def do_DELETE(self):
                self.mutate()

            def mutate(self):
                assert self.headers.get('Authorization') == 'Bot mock-token'
                raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))
                files = []
                if self.headers.get('Content-Type', '').startswith('multipart/'):
                    parts = list(BytesParser(policy=default).parsebytes(
                        ('Content-Type: '+self.headers['Content-Type']+'\r\n\r\n').encode()+raw).iter_parts())
                    body = json.loads(parts[0].get_payload(decode=True))
                    files = [(p.get_filename(), p.get_content_type(), p.get_payload(decode=True)) for p in parts[1:]]
                else:
                    body = json.loads(raw) if raw else None
                server.counter += 1
                identifier = str(server.counter)
                path, _, query = self.path.partition('?')
                query = dict(item.split('=') for item in query.split('&') if item)
                route = path.removeprefix('/api/v10').split('/')
                messages = fixture['messages']
                if route[1] == 'webhooks':
                    hook = hooks.get(route[2])
                    if hook is None or len(route) > 3 and route[3] != hook['token']:
                        self.respond(404, {})
                        return
                    if len(route) == 3:  # bot deletes the webhook
                        del hooks[route[2]]
                        result = {}
                    elif len(route) == 4:  # execute
                        assert query.get('wait') == 'true' and body['allowed_mentions'] == {'parse': []}
                        attachments = []
                        for index, (name, media_type, data) in enumerate(files):
                            key = f'{identifier}{index}'
                            uploads[key] = (data, media_type)
                            attachments.append({'id': key, 'filename': name, 'size': len(data), 'content_type': media_type,
                                                'url': f'http://127.0.0.1:{server.server_port}/attachments/{key}/{name}'})
                        result = {**message_template, 'id': identifier, 'channel_id': query.get('thread_id', hook['channel_id']),
                                  'author': {'id': hook['id'], 'username': body['username'], 'bot': True, 'discriminator': '0000'},
                                  'webhook_id': hook['id'], 'content': body['content'], 'timestamp': now(),
                                  'edited_timestamp': None, 'attachments': attachments, 'embeds': [], 'type': 0}
                        result.pop('message_reference', None)
                        messages.append(result)
                    else:
                        message = next(m for m in messages if m['id'] == route[5] and m.get('webhook_id') == hook['id'])
                        if self.command == 'DELETE':
                            messages.remove(message)
                            result = {}
                        else:
                            message.update(content=body['content'], edited_timestamp=now())
                            result = message
                    server.writes.append((self.command, path, body))
                    self.respond(200, result)
                    return
                if route[-1] == 'webhooks':
                    result = {'id': identifier, 'token': 'tok'+identifier, 'channel_id': route[2], 'name': body['name'], 'type': 1}
                    hooks[identifier] = result
                    server.writes.append((self.command, path, body))
                    self.respond(200, result)
                    return
                if route == ['', 'guilds', '1', 'channels']:
                    result = {'id': identifier, 'guild_id': '1', **body}
                    fixture['channels'].append(result)
                elif route[-1] == 'threads':
                    result = {**thread_template, 'name': body['name'], 'id': identifier, 'parent_id': route[2],
                              'guild_id': '1', 'type': 11,
                              'thread_metadata': {'archived': False, 'locked': False, 'auto_archive_duration': 1440,
                                                  'archive_timestamp': now()}}
                    fixture['threads'].append(result)
                    # Discord announces a new thread in its parent under the thread's ID.
                    messages.append({**message_template, 'id': identifier, 'channel_id': route[2], 'author': fixture['bot'],
                                     'content': body['name'], 'timestamp': now(), 'edited_timestamp': None,
                                     'attachments': [], 'embeds': [], 'type': 18})
                elif self.command == 'PATCH' and len(route) == 3:
                    result = next(t for t in fixture['threads'] if t['id'] == route[2])
                    result['thread_metadata']['archived'] = body['archived']
                elif self.command == 'PATCH':
                    result = next(m for m in messages if m['id'] == route[4])
                    result.update(content=body['content'], edited_timestamp=now())
                elif self.command == 'DELETE':
                    messages[:] = [m for m in messages if m['id'] != route[4]]
                    server.writes.append((self.command, self.path, body))
                    self.respond(204, {})
                    return
                elif route[-1] == 'messages':
                    attachments = []
                    for index, (name, media_type, data) in enumerate(files):
                        key = f'{identifier}{index}'
                        uploads[key] = (data, media_type)
                        attachments.append({'id': key, 'filename': name, 'size': len(data), 'content_type': media_type,
                                            'url': f'http://127.0.0.1:{server.server_port}/attachments/{key}/{name}'})
                    result = {**message_template, 'id': identifier, 'channel_id': route[2], 'author': fixture['bot'],
                              'content': body['content'], 'timestamp': now(), 'edited_timestamp': None,
                              'attachments': attachments, 'embeds': [], 'type': 19 if 'message_reference' in body else 0}
                    result.pop('message_reference', None)
                    if 'message_reference' in body:
                        result['message_reference'] = body['message_reference']
                    assert body['allowed_mentions'] == {'parse': [], 'replied_user': False}
                    messages.append(result)
                else:
                    self.respond(404, {})
                    return
                server.writes.append((self.command, self.path, body))
                self.respond(200, result)

        server.RequestHandlerClass = Handler
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server, grouping.Client('mock-token', f'http://127.0.0.1:{server.server_port}/api/v10')

    def test_plan_is_deterministic_labelled_and_interleaved(self):
        plan = grouping.plan()
        self.assertEqual(plan, grouping.plan())
        posts = plan['posts']
        self.assertEqual(len({p['key'] for p in posts}), len(posts))
        self.assertTrue(all(p['conversation'] or p['key'].count('?') for p in posts))
        for channel in grouping.CHANNELS:
            order = [p['conversation'] for p in posts if p['channel'] == channel and p['conversation']]
            switches = sum(a != b for a, b in zip(order, order[1:]))
            self.assertGreater(switches, len(order) // 3, channel)
        # Revived topics resume with a reply to their opening message.
        revived = [p for p in posts if p['reply'] and p['reply'].endswith('#0') and not p['key'].endswith('#1')]
        self.assertTrue({'flaky-test', 'retro-notes'} <= {p['conversation'] for p in revived})
        self.assertTrue(all(name in grouping.FILES for p in posts for name in p['files']))

    def test_seed_export_verify_and_score_corpus(self):
        server, client = self.server()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            state = grouping.seed(client, '1', root/'seed')
            writes = len(server.writes)
            self.assertEqual(grouping.seed(client, '1', root/'seed'), state)
            self.assertEqual(len(server.writes), writes)
            command = [str(ROOT/'target/debug/discord-migration'), 'export', '--scope', str(root/'seed/scope.toml'),
                       '--archive', str(root/'archive'), '--mock-api', client.endpoint]
            export = subprocess.run(command, capture_output=True, text=True, timeout=60)
            self.assertEqual(export.returncode, 0, export.stderr)
            report = grouping.verify(root/'seed/seed.json', root/'archive/archive.json', root/'archive/corpus.json')
            plan = grouping.plan()
            self.assertEqual(report['messages'], len(plan['posts']) - len(plan['deletes']))
            self.assertGreater(report['labelled'], 100)
            corpus = json.loads((root/'archive/corpus.json').read_text())
            labels = corpus['cases'][0]['labels']
            archive = json.loads((root/'archive/archive.json').read_text())
            self.assertEqual(set(labels), set(archive['messages']))
            evaluation = subprocess.run([str(ROOT/'target/debug/discord-migration'), 'evaluate', '--corpus',
                                         str(root/'archive/corpus.json'), '--split', 'development',
                                         '--output', str(root/'baseline.json')], capture_output=True, text=True, timeout=60)
            self.assertEqual(evaluation.returncode, 0, evaluation.stderr)
            aggregate = json.loads(evaluation.stdout)
            self.assertEqual(aggregate['labeled_messages'], report['labelled'])
            # Everything was posted seconds apart, so the time-gap baseline merges each channel.
            self.assertLess(aggregate['pair_precision'], 0.5)
            with self.assertRaisesRegex(ValueError, 'already exists'):
                grouping.verify(root/'seed/seed.json', root/'archive/archive.json', root/'archive/corpus.json')
            edited = next(iter(plan['edits']))
            archive['messages'][state['messages'][edited]]['content']['value'] = 'changed'
            (root/'archive/archive.json').write_text(json.dumps(archive))
            with self.assertRaisesRegex(ValueError, 'mismatch'):
                grouping.verify(root/'seed/seed.json', root/'archive/archive.json')

    def test_persona_seed_posts_as_webhooks_and_verifies_authors(self):
        server, client = self.server()
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            state = grouping.seed(client, '1', root/'seed', personas=True)
            writes = len(server.writes)
            self.assertEqual(grouping.seed(client, '1', root/'seed', personas=True), state)
            self.assertEqual(len(server.writes), writes)
            plan = grouping.plan(True)
            hooks = {(p['webhook_channel'], p['persona']) for p in plan['posts'] if p['persona']}
            self.assertEqual(len(state['webhooks']), len(hooks))
            # Every webhook is deleted once seeding completes.
            deleted = [path for method, path, _ in server.writes if method == 'DELETE' and path.count('/') == 4]
            self.assertEqual(len(deleted), len(hooks))
            command = [str(ROOT/'target/debug/discord-migration'), 'export', '--scope', str(root/'seed/scope.toml'),
                       '--archive', str(root/'archive'), '--mock-api', client.endpoint]
            export = subprocess.run(command, capture_output=True, text=True, timeout=60)
            self.assertEqual(export.returncode, 0, export.stderr)
            report = grouping.verify(root/'seed/seed.json', root/'archive/archive.json', root/'archive/corpus.json')
            self.assertEqual(report['messages'], len(plan['posts']) - len(plan['deletes']))
            archive = json.loads((root/'archive/archive.json').read_text())
            authors = {m['author_id'] for m in archive['messages'].values()}
            self.assertEqual(len(authors), len(hooks) + 1)
            corpus = json.loads((root/'archive/corpus.json').read_text())
            self.assertEqual(corpus['cases'][0]['id'], 'dmp-grouping')
            # Persona text no longer carries the speaker name; replies still do.
            persona_post = next(p for p in plan['posts'] if p['persona'])
            message = archive['messages'][state['messages'][persona_post['key']]]
            self.assertFalse(message['content']['value'].startswith(persona_post['persona']+':'))
            archive['messages'][state['messages'][persona_post['key']]]['author_id'] = state['bot_id']
            (root/'archive/archive.json').write_text(json.dumps(archive))
            with self.assertRaisesRegex(ValueError, 'mismatch'):
                grouping.verify(root/'seed/seed.json', root/'archive/archive.json')

    def test_cli_preview_makes_no_requests(self):
        result = subprocess.run([sys.executable, str(ROOT/'scripts/seed_grouping.py'), '--guild', '1'],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['scenario'], 'grouping')


if __name__ == '__main__':
    unittest.main()
