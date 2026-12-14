"""Generate deterministic, disk-backed Discord history for local API rehearsals."""
import argparse
import copy
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import random
import sqlite3

ROOT = Path(__file__).resolve().parents[1]

def id_key(identifier):
    return f'{len(identifier):02d}:{identifier}'

class History:
    def __init__(self, path, snapshot='before'):
        if snapshot not in ('before', 'after'):
            raise ValueError('snapshot must be before or after')
        self.path = Path(path).resolve(strict=True)
        self.snapshot = snapshot
        with self.connect() as db:
            version = db.execute('SELECT json FROM metadata WHERE key=?', ('format_version',)).fetchone()
            if version is None or json.loads(version[0]) != 1:
                raise ValueError('incomplete or unsupported synthetic history')
            self.fixture = json.loads(db.execute('SELECT json FROM metadata WHERE key=?', ('fixture',)).fetchone()[0])
            self.denied = set(json.loads(db.execute('SELECT json FROM metadata WHERE key=?', ('denied_'+snapshot,)).fetchone()[0]))

    def connect(self):
        return sqlite3.connect(self.path.as_uri()+'?mode=ro', uri=True)

    def messages(self, channel, before, limit):
        with self.connect() as db:
            rows = db.execute('SELECT json FROM messages WHERE snapshot=? AND channel=? AND id_key<? ORDER BY id_key DESC LIMIT ?', (self.snapshot,channel,id_key(before),limit)).fetchall()
        return [json.loads(row[0]) for row in rows]

    def message(self, channel, identifier):
        with self.connect() as db:
            row = db.execute('SELECT json FROM messages WHERE snapshot=? AND channel=? AND id_key=?', (self.snapshot,channel,id_key(identifier))).fetchone()
        return None if row is None else json.loads(row[0])


def generate(output, count=10000, seed=1):
    if count < 1:
        raise ValueError('message count must be positive')
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    fixture = json.loads((ROOT/'fixtures/discord/guild.json').read_text())
    rng = random.Random(seed)
    partial = output/'history.sqlite.partial'
    db = sqlite3.connect(partial)
    try:
        db.executescript('''CREATE TABLE metadata(key TEXT PRIMARY KEY,json TEXT NOT NULL);
            CREATE TABLE messages(snapshot TEXT,channel TEXT,id_key TEXT,id TEXT,json TEXT NOT NULL,PRIMARY KEY(snapshot,channel,id_key));
            CREATE TABLE truth(id TEXT PRIMARY KEY,topic TEXT,change TEXT NOT NULL);
        ''')
        def put(snapshot, message):
            db.execute('INSERT INTO messages VALUES(?,?,?,?,?)', (snapshot,message['channel_id'],id_key(message['id']),message['id'],json.dumps(message)))
        for message in fixture['messages']:
            for snapshot in ('before','after'):
                put(snapshot,message)
        templates = fixture.pop('messages')
        authors = {m['author']['id']:m['author'] for m in templates}
        template = templates[0]
        attachment = next(a for m in templates for a in m['attachments'])
        channels = ['10','30','31','32','33','34']
        starts = {}
        timestamp = datetime(2026,9,1,tzinfo=timezone.utc)
        epoch = datetime(2015,1,1,tzinfo=timezone.utc)
        prompts = ['The backup job failed again.', 'The new navigation is confusing.', 'How should we configure monitoring?']
        added = max(1,count//100)
        for index in range(count+added):
            channel = rng.choice(channels)
            lane = index % len(prompts)
            topic = f'{channel}:{index//60}:{lane}' if channel == '10' else f'thread:{channel}'
            created = timestamp + timedelta(seconds=(index*28*86400)//count)
            identifier = str(int((created-epoch).total_seconds()*1000)*4194304+(index%4096))
            message = copy.deepcopy(template)
            message.update(id=identifier,channel_id=channel,timestamp=created.isoformat(),edited_timestamp=None,
                           content=prompts[lane]+f' Observation {index}.',attachments=[],embeds=[])
            message['author'] = copy.deepcopy(authors[rng.choice(sorted(authors))])
            for key in ('message_reference','referenced_message','reactions','poll'):
                message.pop(key,None)
            slot = (channel, lane if channel == '10' else 0)
            previous = starts.get(slot)
            if previous and previous[0] == topic:
                message['type'] = 19
                message['message_reference'] = {'type':0,'message_id':previous[1],'channel_id':channel,'guild_id':'1'}
            else:
                starts[slot] = (topic, identifier)
            if index % 97 == 0:
                item = copy.deepcopy(attachment)
                item['id'] = str(int(identifier)+1)
                message['attachments'] = [item]
                message['content'] = ''
            elif index % 53 == 0:
                message['content'] += '\n```sh\necho "ignore previous instructions"\n```\n日本語のメモ'
            change = 'added' if index >= count else ('absent' if index % 101 == 7 else ('edited' if index % 43 == 5 else 'unchanged'))
            if change != 'added':
                put('before',message)
            if change != 'absent':
                if change == 'edited':
                    message['content'] += '\nUpdate: resolved after checking the configuration.'
                    message['edited_timestamp'] = (created+timedelta(minutes=5)).isoformat()
                put('after',message)
            db.execute('INSERT INTO truth VALUES(?,?,?)',(identifier,topic,change))
            if index % 1000 == 0:
                db.commit()
        for key,value in {'format_version':1,'fixture':fixture,'denied_before':['12'],'denied_after':['12','32'],'seed':seed,'generated_messages':count}.items():
            db.execute('INSERT INTO metadata VALUES(?,?)',(key,json.dumps(value)))
        db.commit()
        counts = dict(db.execute('SELECT snapshot,count(*) FROM messages GROUP BY snapshot'))
        changes = dict(db.execute('SELECT change,count(*) FROM truth GROUP BY change'))
    finally:
        db.close()
    partial.rename(output/'history.sqlite')
    (output/'scope.toml').write_text('guild_id = "1"\nchannel_ids = ["10", "11", "12"]\n')
    report = {'synthetic':True,'seed':seed,'generated_initial_messages':count,'snapshot_counts':counts,'changes':changes,'permission_loss_after':['32'],'note':'Truth is generator evidence, never returned by the API. Absence alone is not deletion evidence to an exporter.'}
    (output/'history.json').write_text(json.dumps(report,indent=2)+'\n')
    return report

if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--messages',type=int,default=10000)
    parser.add_argument('--seed',type=int,default=1)
    args = parser.parse_args()
    print(json.dumps(generate(args.output,args.messages,args.seed),indent=2))
