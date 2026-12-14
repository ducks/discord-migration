"""Seed a private test guild explicitly; default mode only prints the recipe."""
import argparse
import contextlib
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

ATTACHMENT = b'Discord migration rehearsal attachment\nUnicode: caf\xc3\xa9\n'
API = 'https://discord.com/api/v10'


def snowflake(value):
    if not re.fullmatch(r'[1-9][0-9]*', value) or int(value) > 2**64-1:
        raise ValueError('invalid Discord ID')
    return value


def recipe(guild, count):
    snowflake(guild)
    if not 4 <= count <= 500:
        raise ValueError('message count must be between 4 and 500')
    return {'version': 1, 'guild_id': guild, 'messages': count,
            'creates': 'one restricted category, two text channels, one archived public thread',
            'authors': 'one bot; no simulated real members', 'attachment_sha256': hashlib.sha256(ATTACHMENT).hexdigest()}


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class Client:
    def __init__(self, token, endpoint=API):
        self.endpoint = endpoint.rstrip('/')
        if self.endpoint != API:
            url = urlsplit(self.endpoint)
            if (url.scheme != 'http' or url.hostname not in ('127.0.0.1', '::1') or
                    url.username or url.password or url.query or url.fragment or token != 'mock-token'):
                raise ValueError('mock API must be literal loopback HTTP with mock-token')
        if not token.strip():
            raise ValueError('DISCORD_BOT_TOKEN is empty')
        self.token = token
        self.next = 0.0
        self.interval = 0.025 if self.endpoint == API else 0.0
        self.opener = build_opener(NoRedirect())

    def request(self, method, path, payload=None, attachment=False, query=None):
        if not path.startswith('/') or '..' in path or '?' in path or ':' in path:
            raise ValueError('invalid route')
        if query:
            if set(query) - {'wait', 'thread_id'} or not all(str(v).isalnum() for v in query.values()):
                raise ValueError('invalid query')
            path += '?' + '&'.join(f'{k}={v}' for k, v in sorted(query.items()))
        data = None if payload is None else json.dumps(payload).encode()
        content_type = 'application/json'
        files = [('rehearsal.txt', 'text/plain', ATTACHMENT)] if attachment is True else (attachment or [])
        if files:
            boundary = 'discord-migration-rehearsal-file'
            data = f'--{boundary}\r\nContent-Disposition: form-data; name="payload_json"\r\nContent-Type: application/json\r\n\r\n'.encode() + data
            for index, (filename, file_type, content) in enumerate(files):
                data += (f'\r\n--{boundary}\r\nContent-Disposition: form-data; name="files[{index}]"; filename="{filename}"\r\n'
                         f'Content-Type: {file_type}\r\n\r\n').encode() + content
            data += f'\r\n--{boundary}--\r\n'.encode()
            content_type = f'multipart/form-data; boundary={boundary}'
        for attempt in range(4):
            time.sleep(max(0, self.next-time.monotonic()))
            self.next = time.monotonic()+self.interval
            request = Request(self.endpoint+path, data=data, method=method,
                              headers={'Authorization': 'Bot '+self.token, 'Content-Type': content_type,
                                       'User-Agent': 'DiscordBot (https://github.com/discourse/discourse, 20261106)'})
            try:
                response = self.opener.open(request, timeout=30)
            except HTTPError as error:
                response = error
            except (URLError, OSError):
                raise RuntimeError('Discord transport failed; write outcome may be unknown') from None
            with response:
                body = response.read(16*1024*1024+1)
                if len(body) > 16*1024*1024:
                    raise RuntimeError('Discord response too large')
                try:
                    value = json.loads(body) if body else {}
                except ValueError:
                    value = None
                if response.code == 429:
                    delays = [response.headers.get('Retry-After'), response.headers.get('X-RateLimit-Reset-After')]
                    if isinstance(value, dict):
                        delays.append(value.get('retry_after'))
                    delay = cooldown(delays)
                    if attempt == 3:
                        raise RuntimeError('Discord rate-limit retry budget exhausted')
                    self.next = max(self.next, time.monotonic()+delay)
                    continue
                if response.headers.get('X-RateLimit-Remaining') == '0':
                    self.next = max(self.next, time.monotonic()+cooldown([response.headers.get('X-RateLimit-Reset-After')]))
                if not 200 <= response.code < 300:
                    raise RuntimeError(f'Discord HTTP {response.code}; response withheld, no write retry')
                if not isinstance(value, dict):
                    raise RuntimeError('Discord returned invalid response')
                return value
        raise RuntimeError('request budget exhausted')


def cooldown(values):
    numbers = [float(v) for v in values if v is not None]
    if not numbers or any(not math.isfinite(v) or v < 0 or v > 86400 for v in numbers):
        raise ValueError('invalid or >24h cooldown; stop and resume after inspection')
    return max(numbers)


def save(path, value):
    temporary = path.with_suffix('.partial')
    with temporary.open('w') as file:
        json.dump(value, file, indent=2)
        file.write('\n')
        file.flush()
        os.fsync(file.fileno())
    temporary.replace(path)
    descriptor = os.open(path.parent, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def scope_file(output, state):
    (output/'scope.toml').write_text('guild_id = '+json.dumps(state['recipe']['guild_id'])+'\nchannel_ids = '+json.dumps(state['channel_ids'])+'\n')


@contextlib.contextmanager
def locked(output):
    output.mkdir(mode=0o700, parents=True, exist_ok=True)
    # A separate SQLite lock survives process termination without a stale lockfile.
    with contextlib.closing(sqlite3.connect(output/'lock.sqlite', timeout=0)) as lock:
        lock.execute('BEGIN EXCLUSIVE')
        yield


class Journal:
    """Records every write before sending it; never guesses at an unknown outcome."""

    def __init__(self, client, output, config, resolve=lambda attachment: attachment):
        self.client = client
        self.path = output/'seed.json'
        self.resolve = resolve
        if self.path.exists():
            self.state = json.loads(self.path.read_text())
            if self.state['recipe'] != config or self.state['endpoint'] != client.endpoint:
                raise ValueError('seed configuration changed; use a new output directory')
        else:
            self.state = {'recipe': config, 'endpoint': client.endpoint, 'steps': {}, 'complete': False}
            self.save()
        if any(step['status'] != 'done' for step in self.state['steps'].values()):
            raise RuntimeError('in-flight write has an unknown outcome; inspect seed.json and the guild before continuing')

    def save(self):
        save(self.path, self.state)

    def preflight(self, guild):
        app = self.client.request('GET', '/applications/@me')
        if not int(app.get('flags', 0)) & ((1 << 18) | (1 << 19)):
            raise RuntimeError('Message Content access must be enabled for the export rehearsal')
        bot = self.client.request('GET', '/users/@me')
        snowflake(bot['id'])
        if not bot.get('bot'):
            raise RuntimeError('a bot account is required')
        actual = self.client.request('GET', '/guilds/'+guild)
        if actual.get('id') != guild:
            raise RuntimeError('guild response does not match requested guild')
        if self.state.get('bot_id', bot['id']) != bot['id']:
            raise RuntimeError('bot identity changed')
        self.state['bot_id'] = bot['id']
        self.save()
        return bot

    def step(self, key, method, route, payload, attachment=False, query=None):
        previous = self.state['steps'].get(key)
        request = [method, route, payload, attachment] + ([query] if query else [])
        if previous:
            if previous['request'] != request:
                raise RuntimeError('seed recipe changed during resume')
            return previous['response']
        self.state['steps'][key] = {'status': 'in_flight', 'request': request}
        self.save()
        response = self.client.request(method, route, payload, self.resolve(attachment), query)
        # A lost response or crash never blindly retries a non-idempotent create.
        if method == 'POST':
            snowflake(response['id'])
        self.state['steps'][key].update(status='done', response=response)
        self.save()
        return response


def seed(client, guild, count, output):
    config = recipe(guild, count)
    with locked(output):
        journal = Journal(client, output, config)
        state = journal.state
        if state['complete']:
            scope_file(output, state)
            return state
        bot = journal.preflight(guild)
        path = journal.path
        step = journal.step

        permissions = [{'id': guild, 'type': 0, 'allow': '0', 'deny': '1024'},
                       {'id': bot['id'], 'type': 1, 'allow': str(1024+2048+65536+32768+(1 << 35)), 'deny': '0'}]
        category = step('category', 'POST', '/guilds/'+guild+'/channels',
                        {'name': 'migration-rehearsal', 'type': 4, 'permission_overwrites': permissions})
        channels = [step('channel-'+str(i), 'POST', '/guilds/'+guild+'/channels',
                         {'name': name, 'type': 0, 'parent_id': category['id'], 'permission_overwrites': permissions})
                    for i, name in enumerate(['interleaved', 'formatting'])]
        expected = []
        roots = {}

        def message(key, channel, content, reply=None, attachment=False):
            payload = {'content': content, 'allowed_mentions': {'parse': [], 'replied_user': False}}
            if reply:
                payload['message_reference'] = {'message_id': reply, 'fail_if_not_exists': True}
            if attachment:
                payload['attachments'] = [{'id': 0, 'filename': 'rehearsal.txt'}]
            result = step(key, 'POST', '/channels/'+channel+'/messages', payload, attachment)
            expected.append({'id': result['id'], 'channel_id': channel, 'content': content,
                             'reply_to': reply, 'attachment_sha256': config['attachment_sha256'] if attachment else None})
            return result['id']

        for i in range(count):
            lane = i % 2
            channel = channels[0 if i < count-2 else 1]['id']
            content = f'[Synthetic {i+1:03d}] Conversation {lane+1}: '+('deployment progress' if lane == 0 else 'documentation questions')
            if i == count-2:
                content += '\n\nUnicode: café 日本語\n||spoiler||\n```ruby\nputs "hello"\n```'
            if i == count-1:
                content += f'\nReference: https://discord.com/channels/{guild}/{channels[0]["id"]}/{roots[0]}'
            identifier = message('message-'+str(i), channel, content,
                                 roots.get(lane) if i < count-2 else None, attachment=i == 0)
            roots.setdefault(lane, identifier)
        thread = step('thread', 'POST', '/channels/'+channels[0]['id']+'/messages/'+roots[0]+'/threads',
                      {'name': 'Archived migration rehearsal', 'auto_archive_duration': 60})
        for i in range(3):
            message('thread-message-'+str(i), thread['id'], f'Synthetic archived thread reply {i+1}')
        step('archive-thread', 'PATCH', '/channels/'+thread['id'], {'archived': True})
        state.update(complete=True, expected=expected, channel_ids=[c['id'] for c in channels], thread_id=thread['id'])
        save(path, state)
        scope_file(output, state)
        return state


def verify(seed_path, archive_path):
    state = json.loads(seed_path.read_text())
    archive = json.loads(archive_path.read_text())
    if not state['complete'] or archive['manifest']['guild_id'] != state['recipe']['guild_id']:
        raise ValueError('incomplete seed or wrong guild')
    if archive['manifest']['completed_at'] is None:
        raise ValueError('export coverage is incomplete')
    scope = set(state['channel_ids']) | {state['thread_id']}
    expected_ids = {m['id'] for m in state['expected']}
    actual_ids = {m['id'] for m in archive['messages'].values() if m['channel_id'] in scope}
    # Discord may insert thread-start system messages. Every authored message must match.
    unexpected = [key for key in actual_ids-expected_ids if archive['messages'][key]['source_type'] in (0, 19)]
    if expected_ids-actual_ids or unexpected:
        raise ValueError('seed message accounting mismatch')
    for expected in state['expected']:
        actual = archive['messages'][expected['id']]
        if (actual['channel_id'] != expected['channel_id'] or actual['author_id'] != state['bot_id'] or
                actual['content'] != {'state': 'available', 'value': expected['content']} or actual['reply_to'] != expected['reply_to']):
            raise ValueError('seed content/author/reply mismatch: '+expected['id'])
        if expected['attachment_sha256']:
            matches = [archive['attachments'][key]['status'] for key in actual['attachment_ids']]
            if len(matches) != 1 or matches[0].get('sha256') != expected['attachment_sha256'] or matches[0]['state'] != 'downloaded':
                raise ValueError('seed attachment mismatch')
            relative = Path(matches[0]['path'])
            source = (archive_path.parent/relative).resolve(strict=True)
            if relative.is_absolute() or not source.is_relative_to(archive_path.parent.resolve()):
                raise ValueError('unsafe archived attachment path')
            if hashlib.sha256(source.read_bytes()).hexdigest() != expected['attachment_sha256']:
                raise ValueError('archived attachment bytes changed')
    if not archive['channels'][state['thread_id']]['archived']:
        raise ValueError('archived thread was not discovered')
    return {'seed_verified': True, 'messages': len(expected_ids), 'guild_id': state['recipe']['guild_id']}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--guild', required=True)
    parser.add_argument('--messages', type=int, default=24)
    parser.add_argument('--output', type=Path)
    parser.add_argument('--apply', action='store_true')
    parser.add_argument('--confirm-guild')
    parser.add_argument('--mock-api')
    parser.add_argument('--verify-archive', type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    config = recipe(args.guild, args.messages)
    if args.verify_archive:
        if not args.output or args.apply:
            parser.error('--verify-archive needs --output and cannot be combined with --apply')
        state_path = args.output/'seed.json'
        if json.loads(state_path.read_text())['recipe']['guild_id'] != args.guild:
            parser.error('seed belongs to a different guild')
        print(json.dumps(verify(state_path, args.verify_archive), indent=2))
    elif not args.apply:
        print(json.dumps(config, indent=2))
    else:
        if args.confirm_guild != args.guild or not args.output:
            parser.error('--apply requires matching --confirm-guild and --output')
        token = 'mock-token' if args.mock_api else os.environ.get('DISCORD_BOT_TOKEN', '')
        result = seed(Client(token, args.mock_api or API), args.guild, args.messages, args.output)
        print(json.dumps({'complete': result['complete'], 'messages': len(result['expected']), 'output': str(args.output)}, indent=2))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, OSError, KeyError, sqlite3.Error) as error:
        print('error: '+str(error), file=sys.stderr)
        sys.exit(1)
