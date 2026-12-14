"""Enrich only the synthetic replay fixture for native loader integration."""
import hashlib
import json
from pathlib import Path
import sys

root = Path(sys.argv[1])
archive = json.loads((root/'archive.json').read_text())
plan = json.loads((root/'plan.json').read_text())
approval = json.loads((root/'approval.json').read_text())
if approval['reviewer'] != 'synthetic-replay' or archive['manifest']['guild_id'] != '1':
    raise ValueError('only the local synthetic replay fixture can be changed')
message = archive['messages']['101']
original = message['content']['value']
extra = '\n<@20> https://discord.com/channels/1/10/100\n'
message['content']['value'] = original+extra
detached = plan.pop('approval')
plan['message_chunks'] = {'101':[original,extra]}
plan['approval'] = detached
plan['identities']['20'] = {'kind':'existing','target_user_id':42}
attachment = next(iter(archive['attachments'].values()))
payload = b'Synthetic native BLOB chunk boundary test.\n'*4096
(root/'native-fixture.txt').write_bytes(payload)
attachment['declared_bytes'] = len(payload)
attachment['status'].update(path='native-fixture.txt',bytes=len(payload),sha256=hashlib.sha256(payload).hexdigest())
encode = lambda value: json.dumps(value,ensure_ascii=False,separators=(',',':')).encode()
archive_bytes = encode(archive)
plan['archive_hash'] = hashlib.sha256(archive_bytes).hexdigest()
plan_bytes = encode(plan)
approval['plan_hash'] = hashlib.sha256(plan_bytes).hexdigest()
(root/'archive.json').write_bytes(archive_bytes)
(root/'plan.json').write_bytes(plan_bytes)
(root/'approval.json').write_bytes(encode(approval))
