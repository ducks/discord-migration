"""Seed a labelled conversation-grouping scenario into a private test guild.

Default mode prints the plan summary and makes no network requests. --apply posts it
under a restricted dm-rehearsal category; --verify-archive reconciles an export and
writes an evaluation corpus whose gold labels come from this plan, not from a model.

--personas posts the same conversations under dmp-rehearsal with one webhook per
persona per channel, so authors are distinct IDs instead of names in the text.
Webhooks cannot reply, so reply lines stay bot posts that keep the name in the text.
The webhooks are deleted once seeding completes.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import struct
import sys
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
from seed_discord import API, Client, Journal, locked, save, snowflake  # noqa: E402

CATEGORY = 'dm-rehearsal'
PERSONA_CATEGORY = 'dmp-rehearsal'
MANAGE_WEBHOOKS = 1 << 29

# Every conversation is hand-written so labels are exact. Line markers:
#   "^"  reply to this conversation's previous line
#   "^1" reply to this conversation's first line (used when a topic is revived)
#   "?"  deliberately ambiguous (spans topics); labelled null, excluded from scoring
# A line may be (text, ["file", ...]) to attach generated files.
CONVERSATIONS = {
    # dm-interleaved: several live topics at once, one revived after a gap.
    'deploy-assets': [
        'Priya: staging deploy failed on the asset precompile step again',
        '^Marco: same error as Tuesday? the sprockets cache one?',
        'Priya: no, this time it is out of memory while building the admin bundle',
        'Marco: the runner only has 4 GB, we bumped the bundle size last week',
        'Priya: can we bump the runner to 8 GB or should I split the bundle?',
        'Marco: bump the runner for now, splitting is a bigger project',
        'Priya: runner bumped, retrying the deploy',
        '^Priya: staging deploy is green',
        'Marco: nice, I will note the memory bump in the infra doc',
    ],
    'docs-search': [
        'Jun: docs search returns nothing for "webhooks", is that just me?',
        'Elena: not just you, the index has not rebuilt since Friday',
        '^Jun: who owns the search index job?',
        'Elena: nobody since Sam left, it was on his cron box',
        'Jun: I can move it to the shared scheduler today',
        'Elena: please do, and add an alert if it fails twice',
        'Jun: moved it, search for webhooks works again',
        '^Elena: confirmed, thanks',
    ],
    'offsite-venue': [
        'Aisha: offsite planning, we need a venue for 14 people in March',
        'Tomas: the place in Porto from last year was good',
        'Aisha: Porto was great but flights from Nairobi were rough for Kofi',
        '^Tomas: fair, Lisbon has better connections',
        'Aisha: I will ask two venues in Lisbon for quotes',
        'Tomas: ask about a quiet room, half of us want to hack in the afternoons',
        'Aisha: quotes are in, the riverside one fits the budget with a quiet room',
        '^Tomas: book it before the March rates change',
    ],
    'flaky-test': [
        'Ben: the user_merger spec failed on main twice this morning',
        'Kofi: it passes locally, smells like an ordering issue',
        '^Ben: I will quarantine it so main stays green',
        'Kofi: ok, I will look at it after the release',
        # Revived much later, after other topics.
        '^1Kofi: back on the flaky user_merger spec, it depends on a sequence id from a previous example',
        'Ben: so it only fails when the badge spec runs first?',
        'Kofi: exactly, I reset the sequence in a before block and it passes 200 random orders',
        '^Ben: un-quarantined it, thanks for chasing that down',
    ],
    'onboarding-mei': [
        'Elena: Mei starts Monday as our new contributor, who can pair with her first week?',
        'Marco: I can take Monday and Tuesday',
        'Jun: I will take Wednesday, she wanted to see the search code anyway',
        '^Elena: great, I will send her the setup guide tonight',
        'Mei: hi all, setup guide worked except the postgres step',
        'Marco: which version did it install?',
        '^Mei: 15, the guide says 16',
        'Marco: the guide is right, I will fix the script default',
        'Mei: reinstalled with 16 and the app boots now',
    ],
    # dm-support: user reports, acknowledgements, and multi-topic messages.
    'sso-loop': [
        'Sara: a customer is stuck in a login loop after enabling SSO',
        'Leo: which identity provider?',
        '^Sara: Okta, redirect goes back to the login page every time',
        'Leo: check whether their callback URL still uses http',
        'Sara: it does, they changed it to https and the loop is gone',
        '^Leo: I will add a warning when the callback scheme does not match',
    ],
    'invoice-vat': [
        'Tomas: invoice question from a German customer, they need the VAT number on the PDF',
        'Aisha: our invoices only show it when the billing country is set',
        '^Tomas: their billing country is empty, they signed up before we required it',
        'Aisha: set it to Germany in the admin and regenerate the invoice',
        'Tomas: regenerated, the VAT number shows now',
        'Aisha: can you check how many old accounts have no billing country?',
        '^Tomas: 212 accounts, I will email them a reminder',
    ],
    'email-bounce': [
        'Kofi: we are seeing bounces for every outlook.com address since yesterday',
        'Leo: bounce reason?',
        '^Kofi: 550 5.7.1, they think we are sending spam',
        'Leo: did the DKIM key rotation finish?',
        'Kofi: the new selector never got published to DNS',
        '^Leo: publish it and request delisting from their sender portal',
        'Kofi: published and requested, bounces are dropping',
    ],
    'dark-mode': [
        'Ben: feature request again, dark mode for the email digest',
        'Sara: +1',
        'Jun: +1, we get this every week',
        'Ben: the digest uses inline styles, dark mode needs media queries most clients strip',
        '^Sara: could we at least avoid pure white backgrounds?',
        'Ben: yes, an off-white background and darker greys is doable',
        'Jun: same here, that would cover most complaints',
        'Ben: done, shipping it with the next digest template change',
    ],
    # dm-planning: longer planning threads with a retro revived after a gap.
    'roadmap-q1': [
        'Elena: Q1 roadmap draft is up, please comment by Thursday',
        'Marco: the migration tooling item has no owner',
        '^Elena: I was hoping you would take it',
        'Marco: I can, but then the API v2 work slips to Q2',
        'Elena: that is acceptable, API v2 has no external deadline',
        'Priya: can we add the runner memory work? it bit us twice already',
        '^Elena: added as a small infra item',
        'Marco: I signed up for migration tooling',
    ],
    'release-3-2': [
        'Priya: release 3.2 checklist: changelog, translations, security review, upgrade notes',
        'Jun: translations are at 94 percent, French is behind',
        '^Priya: is that a blocker?',
        'Jun: no, we can ship and backfill French in a patch',
        'Kofi: security review found one issue in the export endpoint',
        '^Priya: that one is a blocker, how long to fix?',
        'Kofi: a day, it needs a permission check on the job download',
        'Kofi: fix merged, security review signed off',
        'Priya: tagging 3.2 tomorrow morning then',
    ],
    'conference-talk': [
        'Aisha: the CFP for the Berlin conference closes Friday, anyone submitting?',
        'Jun: I would like to talk about the search rewrite',
        '^Aisha: good topic, keep the abstract under 300 words',
        'Jun: draft abstract is in the shared doc',
        'Aisha: cut the second paragraph, the benchmark numbers are the hook',
        '^Jun: trimmed and submitted',
    ],
    'hiring-loop': [
        'Elena: we have three candidates for the infra role in the final loop',
        'Tomas: I can do the systems design interview for all three',
        'Leo: I will take the debugging exercise',
        '^Elena: thanks, schedule them before the holidays if you can',
        'Tomas: two are booked, the third is only free in January',
        'Elena: January is fine for the third',
    ],
    'retro-notes': [
        'Ben: retro notes from the 3.1 release are in the doc',
        'Marco: the biggest item was the late security review',
        '^Ben: agreed, we should start it a week before code freeze',
        # Revived after the release discussion.
        '^1Ben: following up on the 3.1 retro, did starting security review earlier help 3.2?',
        'Kofi: it did, we found the export issue with a day to spare instead of none',
        'Marco: let us keep that in the checklist',
    ],
    # dm-media: attachments of several kinds.
    'design-mockups': [
        ('Aisha: first mockups for the new settings page', ['mockup-settings-a.png', 'mockup-settings-b.png']),
        'Tomas: I prefer B, the grouping is clearer',
        '^Aisha: B it is, I will tighten the spacing',
        ('Aisha: revised B with tighter spacing', ['mockup-settings-b2.png']),
        '^Tomas: looks good, ship it to the team',
    ],
    'contract-review': [
        ('Elena: contract draft from the hosting vendor, please review section 4', ['hosting-contract-draft.pdf']),
        'Leo: section 4 caps their liability at one month of fees, that is low',
        '^Elena: what would you ask for?',
        'Leo: twelve months, or at least six for data loss incidents',
        'Elena: sent our redline asking for twelve',
    ],
    'worker-logs': [
        ('Kofi: full worker log from the stuck queue overnight', ['sidekiq-overnight.log']),
        'Ben: the retries start right after the redis failover at 02:14',
        '^Kofi: yes, workers kept the old connection',
        "Ben: we set reconnect_attempts to 0 last month, I think that is it\n```ruby\nRedis.new(reconnect_attempts: 3)\n```",
        'Kofi: restored 3 reconnect attempts, I will watch tonight',
    ],
    'bug-screenshots': [
        ('Sara: customer screenshots of the broken composer toolbar', ['toolbar-chrome.png', 'toolbar-firefox.png', 'notes.txt']),
        'Jun: only Firefox is broken, the toolbar wraps',
        '^Sara: their notes say it started after the 3.2 upgrade',
        'Jun: the new toolbar uses gap on a flex row, older Firefox ESR lacks it',
        'Sara: they are on ESR 102, I will tell them a fix is coming',
    ],
    # Thread conversations.
    'thread-cache-incident': [
        'Marco: incident thread for the cache stampede this afternoon',
        'Priya: hit rate dropped to zero at 15:02 when the cache cluster restarted',
        'Marco: every request recomputed the homepage at once',
        'Priya: adding request coalescing on the homepage key',
        'Marco: coalescing deployed, load is back to normal',
        'Priya: writing the postmortem now',
    ],
    'thread-sso-deep-dive': [
        'Leo: deep dive on the SSO callback warning',
        'Sara: should the warning block saving or just show?',
        'Leo: show only, some customers terminate TLS at a proxy and see http internally',
        'Sara: makes sense, maybe link to the proxy docs in the warning',
        'Leo: added the link',
    ],
    'thread-release-notes': [
        'Priya: release notes draft for 3.2',
        'Jun: mention the search index alerting, users asked about it',
        'Kofi: and the export permission fix, without details until the advisory',
        'Priya: both added, publishing with the tag',
    ],
    'thread-logo-variants': [
        ('Aisha: logo variants for the conference booth', ['logo-dark.png', 'logo-light.png']),
        'Tomas: the dark one reads better from a distance',
        'Aisha: dark it is, ordering the banner',
    ],
}

# Mid-conversation edits and one deletion exercise those paths with real API behaviour.
EDITS = [('deploy-assets', 2, 'Priya: no, this time it is out of memory while building the admin JS bundle'),
         ('invoice-vat', 6, '^Tomas: 214 accounts, I will email them a reminder')]
DELETES = [('dark-mode', 2)]

# Each channel posts its conversations woven together; a list of conversation names
# shares one weave, and a later weave revives a conversation where it left off.
CHANNELS = {
    'dm-interleaved': [(['deploy-assets', 'docs-search', 'flaky-test:4'], 'thread-cache-incident'),
                       (['offsite-venue:4', 'onboarding-mei:5'], None),
                       (['flaky-test', 'onboarding-mei', 'offsite-venue'], None)],
    'dm-support': [(['sso-loop', 'invoice-vat', 'email-bounce:4'], 'thread-sso-deep-dive'),
                   (['dark-mode', 'email-bounce'], None)],
    'dm-planning': [(['roadmap-q1', 'retro-notes:3', 'release-3-2'], 'thread-release-notes'),
                    (['conference-talk', 'hiring-loop', 'retro-notes'], None)],
    'dm-media': [(['design-mockups', 'contract-review'], 'thread-logo-variants'),
                 (['worker-logs', 'bug-screenshots'], None)],
}
ARCHIVED_THREADS = {'thread-cache-incident'}
# Plain-text ambiguous messages that span two topics; labelled null.
AMBIGUOUS = {
    'dm-support': [(1, '?Leo: unrelated, but both the SSO fix and the bounce fix should go in the next status update')],
    'dm-planning': [(0, '?Elena: reminder that the roadmap comments and the 3.2 checklist are both due Thursday')],
}


def png(width, height, rgb):
    raw = b''.join(b'\x00' + bytes(rgb) * width for _ in range(height))
    chunk = lambda kind, data: struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', width, height, 8, 2, 0, 0, 0)) +
            chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b''))


def pdf(text):
    stream = f'BT /F1 12 Tf 72 720 Td ({text}) Tj ET'.encode()
    objects = [b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
               b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
               b'<< /Length %d >>\nstream\n' % len(stream) + stream + b'\nendstream',
               b'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>']
    body, offsets = b'%PDF-1.4\n', []
    for number, value in enumerate(objects, 1):
        offsets.append(len(body))
        body += b'%d 0 obj\n' % number + value + b'\nendobj\n'
    xref = len(body)
    body += b'xref\n0 %d\n0000000000 65535 f \n' % (len(objects) + 1) + b''.join(b'%010d 00000 n \n' % o for o in offsets)
    return body + b'trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n' % (len(objects) + 1, xref)


def log(size):
    lines, total, n = [], 0, 0
    while total < size:
        line = f'2026-12-12T02:{n // 600 % 60:02d}:{n // 10 % 60:02d}Z WARN job=DigestEmail jid={n:08x} retry={n % 25} error=Redis::ConnectionError\n'
        lines.append(line)
        total += len(line)
        n += 1
    return ''.join(lines).encode()[:size]


FILES = {
    'mockup-settings-a.png': ('image/png', lambda: png(320, 200, (52, 120, 246))),
    'mockup-settings-b.png': ('image/png', lambda: png(320, 200, (46, 160, 67))),
    'mockup-settings-b2.png': ('image/png', lambda: png(320, 200, (40, 140, 60))),
    'hosting-contract-draft.pdf': ('application/pdf', lambda: pdf('Synthetic hosting contract draft, section 4: liability')),
    'sidekiq-overnight.log': ('text/plain', lambda: log(3 * 1024 * 1024)),
    'toolbar-chrome.png': ('image/png', lambda: png(640, 80, (230, 230, 230))),
    'toolbar-firefox.png': ('image/png', lambda: png(640, 120, (250, 200, 200))),
    'notes.txt': ('text/plain', lambda: 'Started after upgrading to 3.2. Firefox ESR 102 on Windows.\n'.encode()),
    'logo-dark.png': ('image/png', lambda: png(256, 256, (20, 20, 30))),
    'logo-light.png': ('image/png', lambda: png(256, 256, (245, 245, 240))),
}


def file_bytes(name):
    return FILES[name][1]()


def resolve(attachment):
    return [(name, FILES[name][0], file_bytes(name)) for name in attachment] if attachment else None


def weave(channel, groups, rng, cursors):
    """Interleave conversations by turns, never posting two lines of one topic when another is waiting."""
    order = []
    for names, thread in groups:
        remaining = {}
        for spec in names:
            name, _, stop = spec.partition(':')
            end = int(stop) if stop else len(CONVERSATIONS[name])
            remaining[name] = list(range(cursors.get(name, 0), end))
            cursors[name] = end
        last = None
        while any(remaining.values()):
            live = [n for n in remaining if remaining[n]]
            choices = [n for n in live if n != last] or live
            last = rng.choice(choices)
            order.append(('post', channel, last, remaining[last].pop(0)))
        if thread:
            order.append(('thread', channel, thread, None))
            order.extend(('post', thread, thread, i) for i in range(len(CONVERSATIONS[thread])))
    return order


def plan(personas=False):
    value = base_plan()
    return with_personas(value) if personas else value


def with_personas(value):
    """Rename channels to dmp-* and move speaker names from text to per-persona webhooks."""
    rename = {name: 'dmp-'+name.removeprefix('dm-') for name in value['channels']}
    for thread in value['threads']:
        thread['parent'] = rename[thread['parent']]
    parents = {t['key']: t['parent'] for t in value['threads']}
    personas = {}
    for post in value['posts']:
        post['channel'] = rename.get(post['channel'], post['channel'])
        post['webhook_channel'] = parents.get(post['channel'], post['channel'])
        name, separator, body = post['content'].partition(': ')
        if not separator or not name.isalpha():
            raise ValueError('persona lines must start with "Name: "')
        post['persona'] = None if post['reply'] else name
        if post['persona']:
            post['content'] = body
        personas[post['key']] = post['persona']
    value['edits'] = {key: text.partition(': ')[2] if personas[key] else text for key, text in value['edits'].items()}
    value['category'] = PERSONA_CATEGORY
    value['channels'] = [rename[name] for name in value['channels']]
    return value


def base_plan():
    rng = random.Random(20261212)
    cursors, posts, threads = {}, [], []
    for channel, groups in CHANNELS.items():
        ambiguous = dict(AMBIGUOUS.get(channel, []))
        for group_index, event in enumerate(weave(channel, groups, rng, cursors)):
            kind, where, name, index = event
            if kind == 'thread':
                threads.append({'key': name, 'parent': where, 'name': name.removeprefix('thread-'),
                                'archive': name in ARCHIVED_THREADS})
                continue
            line = CONVERSATIONS[name][index]
            text, files = line if isinstance(line, tuple) else (line, [])
            reply = None
            if text.startswith('^1'):
                text, reply = text[2:], f'{name}#0'
            elif text.startswith('^'):
                text, reply = text[1:], f'{name}#{index - 1}'
            posts.append({'key': f'{name}#{index}', 'channel': where, 'conversation': name,
                          'content': text, 'reply': reply, 'files': files})
        for position, text in sorted(ambiguous.items(), reverse=True):
            # Place each ambiguous message after the channel's first third of posts.
            channel_posts = [i for i, p in enumerate(posts) if p['channel'] == channel]
            at = channel_posts[len(channel_posts) // 3 + position]
            posts.insert(at, {'key': f'{channel}?{position}', 'channel': channel, 'conversation': None,
                              'content': text.removeprefix('?'), 'reply': None, 'files': []})
    edits = {f'{name}#{index}': text.removeprefix('^') for name, index, text in EDITS}
    deletes = [f'{name}#{index}' for name, index in DELETES]
    keys = {p['key'] for p in posts}
    replied = {p['reply'] for p in posts if p['reply']}
    if not set(edits) <= keys or not set(deletes) <= keys or replied & set(deletes) or not replied <= keys:
        raise ValueError('edits, deletes and replies must reference planned posts; deleted posts cannot be replied to')
    return {'category': CATEGORY, 'channels': list(CHANNELS), 'threads': threads, 'posts': posts,
            'edits': edits, 'deletes': deletes,
            'files': {name: hashlib.sha256(file_bytes(name)).hexdigest() for name in FILES}}


def recipe(guild, personas=False):
    snowflake(guild)
    value = plan(personas)
    config = {'version': 1, 'scenario': 'grouping-personas' if personas else 'grouping', 'guild_id': guild,
              'plan_sha256': hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest(),
              'posts': len(value['posts']), 'conversations': len({p['conversation'] for p in value['posts'] if p['conversation']}),
              'creates': f"restricted {value['category']} category, {len(CHANNELS)} text channels, {len(value['threads'])} public threads",
              'authors': 'one bot; personas are message text, not accounts'}
    if personas:
        hooks = {(p['webhook_channel'], p['persona']) for p in value['posts'] if p['persona']}
        config['creates'] += f', {len(hooks)} temporary webhooks'
        config['authors'] = 'one webhook per persona per channel; replies are bot posts with the name in text'
    return config


def seed(client, guild, output, personas=False):
    config = recipe(guild, personas)
    value = plan(personas)
    with locked(output):
        journal = Journal(client, output, config, resolve)
        state = journal.state
        if not state['complete']:
            bot = journal.preflight(guild)
            step = journal.step
            permissions = [{'id': guild, 'type': 0, 'allow': '0', 'deny': '1024'},
                           {'id': bot['id'], 'type': 1, 'deny': '0',
                            'allow': str(1024 + 2048 + 65536 + 32768 + (1 << 34) + (1 << 35) + (1 << 38) +
                                         (MANAGE_WEBHOOKS if personas else 0))}]
            category = step('category', 'POST', f'/guilds/{guild}/channels',
                            {'name': value['category'], 'type': 4, 'permission_overwrites': permissions})
            ids = {}
            for name in value['channels']:
                ids[name] = step('channel:'+name, 'POST', f'/guilds/{guild}/channels',
                                 {'name': name, 'type': 0, 'parent_id': category['id'], 'permission_overwrites': permissions})['id']
            threads = {t['key']: t for t in value['threads']}
            messages, hooks = {}, {}

            def hook(post):
                key = f"{post['webhook_channel']}:{post['persona']}"
                if key not in hooks:
                    hooks[key] = step('webhook:'+key, 'POST', f"/channels/{ids[post['webhook_channel']]}/webhooks",
                                      {'name': post['persona']})
                webhook = hooks[key]
                query = {'wait': 'true'}
                if post['channel'] in threads:
                    query['thread_id'] = ids[post['channel']]
                return f"/webhooks/{webhook['id']}/{webhook['token']}", query

            for post in value['posts']:
                where = post['channel']
                if where in threads and where not in ids:
                    thread = threads[where]
                    ids[where] = step('thread:'+where, 'POST', f"/channels/{ids[thread['parent']]}/threads",
                                      {'name': thread['name'], 'type': 11, 'auto_archive_duration': 1440})['id']
                if post.get('persona'):
                    route, query = hook(post)
                    payload = {'content': post['content'], 'username': post['persona'], 'allowed_mentions': {'parse': []}}
                    if post['files']:
                        payload['attachments'] = [{'id': i, 'filename': name} for i, name in enumerate(post['files'])]
                    messages[post['key']] = step('post:'+post['key'], 'POST', route, payload,
                                                 post['files'] or False, query)['id']
                    continue
                payload = {'content': post['content'], 'allowed_mentions': {'parse': [], 'replied_user': False}}
                if post['reply']:
                    payload['message_reference'] = {'message_id': messages[post['reply']], 'fail_if_not_exists': True}
                if post['files']:
                    payload['attachments'] = [{'id': i, 'filename': name} for i, name in enumerate(post['files'])]
                messages[post['key']] = step('post:'+post['key'], 'POST', f'/channels/{ids[where]}/messages',
                                             payload, post['files'] or False)['id']
            posts = {p['key']: p for p in value['posts']}
            for key, content in value['edits'].items():
                post = posts[key]
                if post.get('persona'):
                    route, query = hook(post)
                    query.pop('wait')
                    step('edit:'+key, 'PATCH', f'{route}/messages/{messages[key]}', {'content': content}, False, query)
                else:
                    step('edit:'+key, 'PATCH', f"/channels/{ids[post['channel']]}/messages/{messages[key]}", {'content': content})
            for key in value['deletes']:
                post = posts[key]
                if post.get('persona'):
                    route, query = hook(post)
                    query.pop('wait')
                    step('delete:'+key, 'DELETE', f'{route}/messages/{messages[key]}', None, False, query)
                else:
                    step('delete:'+key, 'DELETE', f"/channels/{ids[post['channel']]}/messages/{messages[key]}", None)
            for thread in value['threads']:
                if thread['archive']:
                    step('archive:'+thread['key'], 'PATCH', f"/channels/{ids[thread['key']]}", {'archived': True})
            # Deleting the webhooks revokes the tokens kept in this journal; posts keep their authors.
            for key, webhook in hooks.items():
                step('unhook:'+key, 'DELETE', f"/webhooks/{webhook['id']}", None)
            state.update(complete=True, ids=ids, messages=messages,
                         **({'webhooks': {key: webhook['id'] for key, webhook in hooks.items()}} if personas else {}))
            journal.save()
        (output/'scope.toml').write_text('guild_id = '+json.dumps(guild)+'\nchannel_ids = ' +
                                         json.dumps([state['ids'][name] for name in value['channels']])+'\n')
        return state


def verify(seed_path, archive_path, corpus_path=None):
    """Reconcile an export against the plan; optionally write a gold-labelled evaluation corpus."""
    state = json.loads(seed_path.read_text())
    archive = json.loads(archive_path.read_text())
    personas = state['recipe']['scenario'] == 'grouping-personas'
    value = plan(personas)
    if not state['complete'] or state['recipe'] != recipe(state['recipe']['guild_id'], personas):
        raise ValueError('incomplete seed or plan changed since seeding')
    if archive['manifest']['guild_id'] != state['recipe']['guild_id'] or archive['manifest']['completed_at'] is None:
        raise ValueError('export is for another guild or incomplete')
    ids, messages = state['ids'], state['messages']
    threads = {t['key'] for t in value['threads']}
    deleted = {messages[k] for k in value['deletes']}
    labels = {}
    for post in value['posts']:
        identifier = messages[post['key']]
        actual = archive['messages'].get(identifier)
        if identifier in deleted:
            if actual is not None:
                raise ValueError('deleted message still exported: '+post['key'])
            continue
        if actual is None:
            raise ValueError('seeded message missing from export: '+post['key'])
        content = value['edits'].get(post['key'], post['content'])
        reply = messages[post['reply']] if post['reply'] else None
        author = state['webhooks'][f"{post['webhook_channel']}:{post['persona']}"] if post.get('persona') else state['bot_id']
        if (actual['channel_id'] != ids[post['channel']] or actual['author_id'] != author or
                actual['content'] != {'state': 'available', 'value': content} or actual['reply_to'] != reply or
                (actual['edited_at'] is None) == (post['key'] in value['edits'])):
            raise ValueError('seed content/author/reply/edit mismatch: '+post['key'])
        attachments = [archive['attachments'][a] for a in actual['attachment_ids']]
        if (sorted(a['filename'] for a in attachments) != sorted(post['files']) or
                any(a['status'].get('state') != 'downloaded' or a['status'].get('sha256') != value['files'][a['filename']]
                    for a in attachments)):
            raise ValueError('seed attachment mismatch: '+post['key'])
        for attachment in actual['attachment_ids']:
            status = archive['attachments'][attachment]['status']
            source = (archive_path.parent/status['path']).resolve(strict=True)
            if Path(status['path']).is_absolute() or not source.is_relative_to(archive_path.parent.resolve()):
                raise ValueError('unsafe archived attachment path')
            if hashlib.sha256(source.read_bytes()).hexdigest() != status['sha256']:
                raise ValueError('archived attachment bytes changed')
        # Native threads are grouped by structure, so the corpus scores unthreaded grouping only.
        labels[identifier] = None if post['channel'] in threads else post['conversation']
    expected = set(labels) | deleted
    for identifier, message in archive['messages'].items():
        if identifier not in expected:
            if message['source_type'] in (0, 19):
                raise ValueError('unexpected authored message in seeded scope: '+identifier)
            labels[identifier] = None  # Discord system notices, such as thread creation.
    for thread in value['threads']:
        channel = archive['channels'].get(ids[thread['key']])
        if channel is None or channel['archived'] != thread['archive']:
            raise ValueError('thread not discovered or archive state differs: '+thread['key'])
    report = {'seed_verified': True, 'messages': len(expected) - len(deleted), 'deleted': len(deleted),
              'labelled': sum(v is not None for v in labels.values()), 'guild_id': state['recipe']['guild_id']}
    if corpus_path:
        case = 'dmp-grouping' if personas else 'dm-grouping'
        corpus = {'schema_version': 1,
                  'provenance': 'synthetic labelled grouping scenario seeded into a private Discord guild; ' +
                                state['recipe']['authors'] + '; not representative real history',
                  'cases': [{'id': case, 'split': 'development', 'block_id': case,
                             'archive': os.path.relpath(archive_path, corpus_path.parent),
                             'labels': dict(sorted(labels.items()))}]}
        if corpus_path.exists():
            raise ValueError('corpus output already exists')
        save(corpus_path, corpus)
        report['corpus'] = str(corpus_path)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--guild', required=True)
    parser.add_argument('--output', type=Path)
    parser.add_argument('--apply', action='store_true')
    parser.add_argument('--confirm-guild')
    parser.add_argument('--mock-api')
    parser.add_argument('--verify-archive', type=Path)
    parser.add_argument('--corpus', type=Path, help='with --verify-archive, write an evaluation corpus here')
    parser.add_argument('--personas', action='store_true', help='post as per-persona webhooks into dmp-* channels')
    args = parser.parse_args()
    os.umask(0o077)
    config = recipe(args.guild, args.personas)
    if args.verify_archive:
        if not args.output or args.apply:
            parser.error('--verify-archive needs --output and cannot be combined with --apply')
        print(json.dumps(verify(args.output/'seed.json', args.verify_archive, args.corpus), indent=2))
    elif not args.apply:
        print(json.dumps(config, indent=2))
    else:
        if args.confirm_guild != args.guild or not args.output:
            parser.error('--apply requires matching --confirm-guild and --output')
        token = 'mock-token' if args.mock_api else os.environ.get('DISCORD_BOT_TOKEN', '')
        state = seed(Client(token, args.mock_api or API), args.guild, args.output, args.personas)
        print(json.dumps({'complete': state['complete'], 'posts': len(state['messages']), 'output': str(args.output)}, indent=2))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, RuntimeError, OSError, KeyError) as error:
        print('error: '+str(error), file=sys.stderr)
        sys.exit(1)
