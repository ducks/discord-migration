import copy
from datetime import datetime, timezone
from email.parser import BytesParser
from email.policy import default
import json
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT/'scripts'))
import seed_discord as seed
import mock_discord


class SeedTests(unittest.TestCase):
    def server(self, fail=None):
        fixture = json.loads((ROOT/'fixtures/discord/guild.json').read_text())
        message_template = copy.deepcopy(fixture['messages'][0])
        thread_template = copy.deepcopy(fixture['threads'][0])
        fixture['channels'], fixture['threads'], fixture['messages'] = [], [], []
        server = mock_discord.create_server(fixture=fixture, media_data=seed.ATTACHMENT)
        base = server.RequestHandlerClass
        server.writes = []
        server.mutations = 0
        server.counter = 1000
        server.failed = False
        server.readonly_requests = []

        class Handler(base):
            def do_GET(self):
                server.readonly_requests.append(self.path)
                if self.path == '/api/v10/guilds/1':
                    self.respond(200, {'id': '1', 'name': 'Test guild'})
                else:
                    super().do_GET()

            def do_POST(self):
                self.mutate()

            def do_PATCH(self):
                self.mutate()

            def mutate(self):
                server.mutations += 1
                if self.headers.get('Authorization') != 'Bot mock-token':
                    self.respond(401, {})
                    return
                raw = self.rfile.read(int(self.headers['Content-Length']))
                if self.headers['Content-Type'].startswith('multipart/'):
                    parts = list(BytesParser(policy=default).parsebytes(('Content-Type: '+self.headers['Content-Type']+'\r\n\r\n').encode()+raw).iter_parts())
                    body = json.loads(parts[0].get_payload(decode=True))
                    assert parts[1].get_payload(decode=True) == seed.ATTACHMENT
                    uploaded = True
                else:
                    body = json.loads(raw)
                    uploaded = False
                if fail == 'rate' and not server.failed:
                    server.failed = True
                    self.respond(429, {}, {'Retry-After': '0.01'})
                    return
                if fail == 'forbidden':
                    self.respond(403, {})
                    return
                if fail == 'persistent-rate':
                    self.respond(429, {'retry_after': 0.001, 'global': True})
                    return
                if fail == 'server-error':
                    self.respond(503, {})
                    return
                if fail == 'redirect':
                    self.respond(307, {}, {'Location': 'https://example.invalid/'})
                    return
                server.counter += 1
                identifier = str(server.counter)
                route = self.path.removeprefix('/api/v10').split('/')
                if route == ['', 'guilds', '1', 'channels']:
                    result = {'id': identifier, 'guild_id': '1', **body}
                    fixture['channels'].append(result)
                elif route[-1] == 'threads':
                    # Discord's thread-from-message ID is the root message ID.
                    result = {**thread_template, **body, 'id': route[-2], 'parent_id': route[2], 'guild_id': '1', 'type': 11,
                              'thread_metadata': {'archived': False, 'locked': False, 'auto_archive_duration': 60,
                                                  'archive_timestamp': datetime.now(timezone.utc).isoformat()}}
                    fixture['threads'].append(result)
                elif self.command == 'PATCH':
                    result = next(t for t in fixture['threads'] if t['id'] == route[2])
                    result['thread_metadata']['archived'] = body['archived']
                elif route[-1] == 'messages':
                    attachments = []
                    if uploaded:
                        attachments = [{'id': identifier+'0', 'filename': 'rehearsal.txt', 'size': len(seed.ATTACHMENT),
                                        'url': f'http://127.0.0.1:{server.server_port}/attachments/file', 'content_type': 'text/plain'}]
                    result = {**message_template, 'id': identifier, 'channel_id': route[2], 'author': fixture['bot'],
                              'content': body['content'], 'timestamp': datetime.now(timezone.utc).isoformat(),
                              'edited_timestamp': None, 'attachments': attachments, 'embeds': [], 'type': 19 if 'message_reference' in body else 0}
                    result.pop('message_reference', None)
                    if 'message_reference' in body:
                        result['message_reference'] = body['message_reference']
                    assert body['allowed_mentions'] == {'parse': [], 'replied_user': False}
                    fixture['messages'].append(result)
                else:
                    self.respond(404, {})
                    return
                server.writes.append((self.command, self.path, body))
                if fail == 'disconnect' and not server.failed:
                    server.failed = True
                    self.connection.shutdown(socket.SHUT_RDWR)
                    self.connection.close()
                    return
                self.respond(200, result)

        server.RequestHandlerClass = Handler
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(worker.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server, seed.Client('mock-token', f'http://127.0.0.1:{server.server_port}/api/v10')

    def test_seed_export_verify_and_resume_without_duplicate_writes(self):
        server, client = self.server('rate')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            result = seed.seed(client, '1', 6, root/'seed')
            self.assertTrue(result['complete'])
            self.assertEqual(len(result['expected']), 9)
            writes = len(server.writes)
            (root/'seed/scope.toml').unlink()
            self.assertEqual(seed.seed(client, '1', 6, root/'seed'), result)
            self.assertTrue((root/'seed/scope.toml').exists())
            self.assertEqual(len(server.writes), writes)
            command = [str(ROOT/'target/debug/discord-migration'), 'export', '--scope', str(root/'seed/scope.toml'),
                       '--archive', str(root/'archive'), '--mock-api', client.endpoint]
            export = subprocess.run(command, capture_output=True, text=True, timeout=20)
            self.assertEqual(export.returncode, 0, export.stderr)
            report = seed.verify(root/'seed/seed.json', root/'archive/archive.json')
            self.assertEqual(report['messages'], 9)
            archive = json.loads((root/'archive/archive.json').read_text())
            first = result['expected'][0]['id']
            archive['messages'][first]['content']['value'] = 'changed'
            (root/'archive/archive.json').write_text(json.dumps(archive))
            with self.assertRaisesRegex(ValueError, 'content/author/reply mismatch'):
                seed.verify(root/'seed/seed.json', root/'archive/archive.json')
            with self.assertRaisesRegex(ValueError, 'configuration changed'):
                seed.seed(client, '1', 7, root/'seed')

    def test_lost_write_response_never_reposts_on_resume(self):
        server, client = self.server('disconnect')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            with self.assertRaises((RuntimeError, OSError)):
                seed.seed(client, '1', 4, root)
            self.assertEqual(len(server.writes), 1)
            with self.assertRaisesRegex(RuntimeError, 'unknown outcome'):
                seed.seed(client, '1', 4, root)
            self.assertEqual(len(server.writes), 1)

    def test_denied_and_redirected_writes_are_not_retried(self):
        for failure, code in [('forbidden', '403'), ('redirect', '307'), ('server-error', '503')]:
            with self.subTest(failure=failure), tempfile.TemporaryDirectory() as temporary:
                server, client = self.server(failure)
                with self.assertRaisesRegex(RuntimeError, 'HTTP '+code):
                    seed.seed(client, '1', 4, Path(temporary))
                self.assertEqual(server.writes, [])
                self.assertEqual(server.mutations, 1)

    def test_persistent_rate_limit_has_a_bounded_budget(self):
        server, client = self.server('persistent-rate')
        with tempfile.TemporaryDirectory() as temporary:
            with self.assertRaisesRegex(RuntimeError, 'retry budget exhausted'):
                seed.seed(client, '1', 4, Path(temporary))
            self.assertEqual(server.mutations, 4)
            self.assertEqual(server.writes, [])

    def test_cli_defaults_to_no_network_and_requires_explicit_guild(self):
        command = [sys.executable, str(ROOT/'scripts/seed_discord.py'), '--guild', '1']
        result = subprocess.run(command, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['messages'], 24)
        result = subprocess.run(command+['--apply', '--confirm-guild', '2'], capture_output=True, text=True)
        self.assertNotEqual(result.returncode, 0)
        for endpoint in ['https://evil.invalid', 'http://localhost', 'http://127.0.0.1@evil.invalid', 'http://127.0.0.1/?x=1']:
            with self.assertRaises(ValueError):
                seed.Client('mock-token', endpoint)
        for delay in ['NaN', '-1', 'inf', '999999']:
            with self.assertRaises(ValueError):
                seed.cooldown([delay])
