"""Convert an approved bundle to pinned Discourse IntermediateDB, without Rails."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import sqlite3
import subprocess
import tempfile
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
import stream_index
import sqlite_budget

ROOT = Path(__file__).resolve().parents[1]
SCHEMA = ROOT/'vendor/discourse'
DELIMITER = '\ue000'


def object_path(root, relative):
    path = Path(relative)
    if not path.parts or path.is_absolute() or '..' in path.parts:
        raise ValueError(f'unsafe source object path: {relative}')
    resolved = (root/path).resolve(strict=True)
    if not resolved.is_relative_to(root) or not resolved.is_file():
        raise ValueError(f'object escapes bundle: {relative}')
    return resolved


def digest_file(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


def database(path, kind, pin, timestamp):
    db = sqlite3.connect(path)
    sqlite_budget.apply(db)
    db.execute('CREATE TABLE schema_migrations(path TEXT NOT NULL PRIMARY KEY,created_at DATETIME NOT NULL,sql_hash TEXT NOT NULL)')
    for source in sorted((SCHEMA/kind).glob('*.sql')):
        content = source.read_bytes()
        expected = pin['files'][str(source.relative_to(SCHEMA))]
        if hashlib.sha256(content).hexdigest() != expected['sha256']:
            raise ValueError(f'vendored schema changed: {source.name}')
        db.executescript(content.decode())
        db.execute('INSERT INTO schema_migrations VALUES(?,?,?)',(source.name,timestamp,expected['sha1']))
    db.commit()
    return db


class Converter:
    def __init__(self, source, output, archive, plan, approval, pin, index):
        if plan.get("destination", "topics") != "topics":
            raise ValueError("native IntermediateDB conversion supports topics only; use importer/run.rb for chat")
        self.source, self.output = source, output
        self.archive, self.plan, self.approval = archive, plan, approval
        self.namespace = f'discord:{archive["manifest"]["guild_id"]}:{plan["archive_hash"][:16]}'
        self.timestamp = archive['manifest']['started_at']
        self.db = database(output/'intermediate.db','intermediate_db_schema',pin,self.timestamp)
        self.mappings = database(output/'mappings.db','mappings_db_schema',pin,self.timestamp)
        self.nonce = secrets.token_hex(8)
        self.sequence = 0
        self.index = index
        self.posts = index.mapping("derived_posts")
        self.provenance = index.mapping("provenance")

    def identifier(self, kind, source_id):
        # Prefixes prevent SQLite NUMERIC affinity rounding unsigned snowflakes to REAL.
        return f'{self.namespace}:{kind}:{source_id}'

    def insert(self, table, **values):
        columns = ','.join('"'+key+'"' for key in values)
        marks = ','.join('?' for _ in values)
        return self.db.execute(f'INSERT INTO {table} ({columns}) VALUES ({marks})',list(values.values()))

    def token(self, kind, owner, **values):
        self.sequence += 1
        placeholder = f'{DELIMITER}{self.nonce}.{kind}.{self.sequence}{DELIMITER}'
        self.insert('embed_'+{'link':'links','mention':'mentions','upload':'uploads'}[kind],owner_id=owner,owner_type=1,placeholder=placeholder,**values)
        return placeholder

    def link(self, owner, source_id, original, label=None):
        target = self.posts.get(source_id)
        if target is None:
            return original
        return self.token('link',owner,target_id=target['id'],target_type=2,url=original,text=label,original_markdown=None)

    def chunks(self, message):
        if message['id'] in self.plan.get('message_chunks',{}):
            return self.plan['message_chunks'][message['id']]
        content = message['content']
        return [content['value'] if content['state']=='available' else '[Discord content unavailable: '+content['value']+']']

    def raw_page(self, identifier):
        page = self.archive['raw_pages'][identifier]
        return stream_index.raw_page(self.index, object_path(self.source,page['path']), page['sha256'])

    def body(self, owner, message, body, first):
        fence = None
        lines = []
        for line in body.splitlines(keepends=True):
            delimiter = re.match(r'^ {0,3}(`{3,}|~{3,})',line)
            if fence:
                if delimiter and delimiter[1][0]==fence[0] and len(delimiter[1])>=len(fence):
                    fence = None
                lines.append(line)
                continue
            if delimiter:
                fence = delimiter[1]
                lines.append(line)
                continue
            if re.match(r'^( {4}|\t)',line) or '`' in line:
                lines.append(line)
                continue
            def reference(match):
                guild, channel, identifier = match.groups()
                source = self.archive['messages'].get(identifier)
                if guild != self.archive['manifest']['guild_id'] or not source or source['channel_id'] != channel:
                    return match[0]
                return self.link(owner,identifier,match[0])
            line = re.sub(r'https://(?:www\.)?(?:discord\.com|discordapp\.com)/channels/(\d+)/(\d+)/(\d+)',reference,line)
            def mention(match):
                identifier = match[1]
                identity = self.plan['identities'].get(identifier)
                if identity is None:
                    return '[Discord user '+identifier+']'
                return self.token('mention',owner,mention_type=1,target_id=self.identifier('user',identifier),name=None,original_markdown=match[0])
            line = re.sub(r'<@!?(\d+)>',mention,line)
            line = re.sub(r'<@&(\d+)>',r'[Discord role \1]',line)
            line = re.sub(r'<#(\d+)>',r'[Discord channel \1]',line)
            line = re.sub(r'<a?:([A-Za-z0-9_]+):(\d+)>',r'[Discord emoji \1 (\2)]',line)
            line = re.sub(r'\|\|(.+?)\|\|',r'[spoiler]\1[/spoiler]',line)
            lines.append(line)
        result = ''.join(lines)
        if first:
            if message['reply_to']:
                reply = message['reply_to']
                parent = self.archive['messages'].get(reply)
                fallback = f'https://discord.com/channels/{self.archive["manifest"]["guild_id"]}/{parent["channel_id"]}/{reply}' if reply in self.posts else f'[Reply to unavailable Discord message {reply}]'
                result += '\n\n'+self.link(owner,reply,fallback,f'Reply to Discord message {reply}')
            for identifier in message['attachment_ids']:
                attachment = self.archive['attachments'][identifier]
                if attachment['status']['state']=='downloaded':
                    result += '\n\n'+self.token('upload',owner,upload_id=self.identifier('upload',identifier),original_markdown=f'[Discord attachment {identifier}: unavailable until imported]')
                else:
                    result += f'\n\n[Discord attachment {identifier}: {attachment["status"]["state"]}]'
            features = {k:v for k,v in self.raw_page(message['raw_page']).get(message['id'],{}).items() if k in ('reactions','poll','sticker_items','components') and v}
            if message['embeds']:
                features['embeds'] = message['embeds']
            if message['source_type'] not in (0,19):
                features['message_type'] = message['source_type']
            if features:
                metadata = json.dumps(features,ensure_ascii=False,indent=2)
                marker = '`'*max(3,1+max((len(x) for x in re.findall('`+',metadata)),default=0))
                result += '\n\nDiscord metadata (preserved data, not native Discourse interactions):\n\n'+marker+'json\n'+metadata+'\n'+marker
        else:
            result += '\n\n'+self.link(owner,message['id'],f'https://discord.com/channels/{self.archive["manifest"]["guild_id"]}/{message["channel_id"]}/{message["id"]}','Continuation of Discord message '+message['id'])
        if not result.strip():
            result = '[Empty Discord message]'
        return result

    def convert(self):
        for identifier, identity in self.plan['identities'].items():
            uid = self.identifier('user',identifier)
            author = self.archive['authors'][identifier]
            self.insert('users',original_id=uid,username=identity.get('username','mapped_'+identifier),original_username=author['name'],name=author['name'],created_at=self.timestamp,trust_level=0,active=0,approved=0,staged=1,admin=0,moderator=0)
            if identity['kind']=='existing':
                self.mappings.execute('INSERT INTO ids VALUES(?,?,?)',(uid,1,identity['target_user_id']))
            else:
                self.insert('user_suspensions',user_id=uid,suspended_at=self.timestamp,suspended_till='3000-01-01T00:00:00Z',reason='Unclaimed Discord migration placeholder')
            self.insert('user_custom_fields',user_id=uid,name='discord_source_id',value=identifier)
        categories = self.index.mapping("derived_categories")
        for category in self.plan['categories'].values():
            previous = categories.setdefault(category['target_key'],category)
            if previous['name'] != category['name']:
                raise ValueError('shared category key has conflicting approved names')
        for identifier, category in categories.items():
            cid = self.identifier('category',identifier)
            self.insert('categories',original_id=cid,name=category['name'],slug='discord-'+hashlib.sha256(identifier.encode()).hexdigest()[:16],user_id=-1,created_at=self.timestamp,read_restricted=1)
            self.insert('category_custom_fields',category_id=cid,name='discord_migration_audience',value=json.dumps(category,sort_keys=True))
        for topic in self.plan['topics']:
            tid = self.identifier('topic',topic['id'])
            number = 0
            for identifier in topic['message_ids']:
                message = self.archive['messages'][identifier]
                self.posts[identifier] = {'id':self.identifier('post',identifier),'topic':tid,'number':number+1}
                number += len(self.chunks(message))
            first = self.archive['messages'][topic['message_ids'][0]]
            self.insert('topics',original_id=tid,category_id=self.identifier('category',self.plan['categories'][topic['channel_id']]['target_key']),title=topic['title'],created_at=first['created_at'],user_id=self.identifier('user',first['author_id']),archetype='regular',visible=1)
        used_media = self.index.mapping("derived_media")
        for topic in self.plan['topics']:
            tid = self.identifier('topic',topic['id'])
            number = 0
            for identifier in topic['message_ids']:
                message = self.archive['messages'][identifier]
                for index, chunk in enumerate(self.chunks(message)):
                    number += 1
                    pid = self.identifier('post',identifier+(f':part:{index+1}' if index else ''))
                    reply = self.posts.get(message['reply_to'])
                    native_reply = reply['id'] if index==0 and reply and reply['topic']==tid and reply['number']<number else None
                    self.insert('posts',original_id=pid,topic_id=tid,user_id=self.identifier('user',message['author_id']),created_at=message['created_at'],post_number=number,sort_order=number,post_type=1,raw=self.body(pid,message,chunk,index==0),original_raw=chunk,reply_to_post_id=native_reply)
                    self.provenance[pid] = {'source_message_id':identifier,'part':index+1,'raw_page':message['raw_page'],'source':{key:message[key] for key in ('channel_id','author_id','source_type','flags','created_at','edited_at','reply_to','attachment_ids')}}
                for attachment in message['attachment_ids']:
                    used_media.setdefault(attachment,message['author_id'])
        for identifier, author in used_media.items():
            attachment = self.archive['attachments'][identifier]
            status = attachment['status']
            if status['state'] != 'downloaded':
                continue
            filename = attachment['filename'].replace('\\','/').split('/')[-1] or 'attachment'
            uid = self.identifier('upload',identifier)
            self.insert('upload_sources',id=uid,filename=filename,origin='discord:'+identifier,user_id=self.identifier('user',author))
            self.db.execute('UPDATE upload_sources SET data=zeroblob(?) WHERE id=?',(status['bytes'],uid))
            rowid = self.db.execute('SELECT rowid FROM upload_sources WHERE id=?',(uid,)).fetchone()[0]
            digest = hashlib.sha256()
            size = 0
            with object_path(self.source,status['path']).open('rb') as file, self.db.blobopen('upload_sources','data',rowid) as blob:
                while block := file.read(65536):
                    digest.update(block)
                    size += len(block)
                    blob.write(block)
            if size != status['bytes'] or digest.hexdigest() != status['sha256']:
                raise ValueError('source attachment changed during conversion')
        self.db.commit()
        self.mappings.commit()
        if self.db.execute('PRAGMA integrity_check').fetchone()[0] != 'ok':
            raise ValueError('intermediate database integrity check failed')
        return {table:self.db.execute(f'SELECT count(*) FROM {table}').fetchone()[0] for table in ('users','categories','topics','posts','upload_sources','embed_links','embed_mentions','embed_uploads')}

    def close(self):
        self.db.close()
        self.mappings.close()


def convert(bundle, output, validator):
    bundle = bundle.resolve(strict=True)
    if output.exists():
        raise ValueError('output already exists')
    def validate():
        result = subprocess.run([str(validator),'validate-bundle','--bundle',str(bundle)],capture_output=True,text=True)
        if result.returncode:
            raise ValueError(result.stderr.strip() or 'bundle validation failed')
    validate()
    index = stream_index.Index()
    try:
        archive = index.document(object_path(bundle,'archive.json'),'archive')
        plan = index.document(object_path(bundle,'plan.json'),'plan')
        approval, approval_hash = stream_index.load_small(object_path(bundle,'approval.json'),with_hash=True)
        source_hashes = {'archive.json':index.hashes['archive'],'plan.json':index.hashes['plan'],'approval.json':approval_hash}
        if index.hashes['plan']!=approval['plan_hash'] or index.hashes['archive']!=plan['archive_hash']:
            raise ValueError('bundle byte hashes do not match approval')
        # The native resolver strips unknown private-use tokens, including in code blocks.
        if index.reserved:
            raise ValueError('source contains reserved native placeholder delimiter U+E000')
    except BaseException:
        index.close()
        raise
    try:
        pin = json.loads((SCHEMA/'schema.json').read_text())
        with tempfile.TemporaryDirectory(prefix='.intermediate-',dir=output.parent) as temporary:
            stage = Path(temporary)
            converter = Converter(bundle,stage,archive,plan,approval,pin,index)
            try:
                counts = converter.convert()
                provenance = converter.provenance
            finally:
                converter.close()
            validate()
            if any(digest_file(object_path(bundle,name))!=expected for name,expected in source_hashes.items()):
                raise ValueError('bundle changed during conversion')
            stream_index.write(stage/'provenance.json',provenance)
            manifest = {'format_version':1,'discourse_schema_revision':pin['revision'],'archive_hash':plan['archive_hash'],'approval':approval,'counts':counts,'category_policy':'All categories restricted; no category group grants encoded by this schema. Apply and audit approved audience separately.','approved_categories':plan['categories'],'source_channels':archive['channels'],'source_attachments':archive['attachments'],'identities':plan['identities'],'exclusions':plan['exclusions'],'accepted_losses':plan['acknowledgements'],'source_cutoff':archive['manifest']['cutoff'],'import_status':'Conversion only. Native target import, account safety, upload privacy and final audience must be qualified separately.','files':{name:digest_file(stage/name) for name in ('intermediate.db','mappings.db','provenance.json')}}
            stream_index.write(stage/'manifest.json',manifest)
            for name in ('intermediate.db','mappings.db','manifest.json','provenance.json'):
                with (stage/name).open('rb') as file:
                    os.fsync(file.fileno())
            if output.exists():
                raise ValueError('output appeared during conversion')
            os.rename(stage,output)
    except BaseException:
        index.close()
        raise
    return manifest

if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundle',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('--validator',type=Path,default=Path(shutil.which('discord-migration') or ROOT/'target/debug/discord-migration'))
    args = parser.parse_args()
    try:
        manifest = convert(args.bundle,args.output.resolve(),args.validator.resolve())
    except (ValueError,OSError,subprocess.CalledProcessError,sqlite3.Error) as error:
        parser.exit(1,f'conversion failed: {error}\n')
    print(json.dumps({'output':str(args.output),'counts':manifest['counts']}))
