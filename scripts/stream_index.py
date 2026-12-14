"""Private SQLite views of portable JSON collections, with bounded record parsing."""
import collections.abc
import hashlib
import io
import json
import math
import weakref
import sqlite3
import sqlite_budget
import tempfile
from pathlib import Path

MAX_RECORD = 1024 * 1024


class HashReader(io.RawIOBase):
    def __init__(self, file):
        self.file = file
        self.digest = hashlib.sha256()

    def readable(self):
        return True

    def readinto(self, buffer):
        size = self.file.readinto(buffer)
        self.digest.update(memoryview(buffer)[:size])
        return size


class Reader:
    def __init__(self, path):
        self.file = Path(path).open('rb')
        self.hash = HashReader(self.file)
        self.input = io.TextIOWrapper(io.BufferedReader(self.hash), encoding='utf-8')
        self.buffer = ''
        self.position = 0
        self.eof = False
        self.decoder = json.JSONDecoder(object_pairs_hook=self.unique, parse_constant=self.invalid_constant)
        self.reserved = False

    @staticmethod
    def invalid_constant(value):
        raise ValueError("non-finite JSON number: "+value)

    @staticmethod
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError('duplicate JSON object key')
            result[key] = value
        return result

    def fill(self):
        self.buffer = self.buffer[self.position:]
        self.position = 0
        block = self.input.read(16384)
        self.eof = not block
        self.buffer += block

    def peek(self):
        while True:
            while self.position < len(self.buffer) and self.buffer[self.position] in " \t\r\n":
                self.position += 1
            if self.position < len(self.buffer):
                return self.buffer[self.position]
            if self.eof:
                return ''
            self.fill()

    def take(self, expected):
        if self.peek() != expected:
            raise ValueError(f'expected JSON delimiter {expected!r}')
        self.position += 1

    def value(self):
        if not self.peek():
            raise ValueError('missing JSON value')
        self.buffer = self.buffer[self.position:]
        self.position = 0
        while True:
            if len(self.buffer) > MAX_RECORD + 16384:
                raise ValueError('JSON record exceeds 1 MiB')
            try:
                value, end = self.decoder.raw_decode(self.buffer)
            except json.JSONDecodeError:
                if self.eof:
                    raise
                self.fill()
                continue
            if not self.eof and (end == len(self.buffer) or self.buffer[end] not in ",]}: \t\r\n"):
                self.fill()
                continue
            if len(self.buffer[:end].encode('utf-8')) > MAX_RECORD:
                raise ValueError('JSON record exceeds 1 MiB')
            if isinstance(value, float) and not math.isfinite(value):
                raise ValueError("non-finite JSON number")
            self.position = end
            if '\ue000' in json.dumps(value, ensure_ascii=False):
                self.reserved = True
            return value

    def object(self, consume):
        self.take('{')
        if self.peek() == '}':
            self.take('}')
            return
        while True:
            key = self.value()
            if not isinstance(key, str):
                raise ValueError('JSON object key is not a string')
            self.take(':')
            consume(key)
            delimiter = self.peek()
            if delimiter == '}':
                self.take('}')
                return
            self.take(',')

    def array(self, consume):
        self.take('[')
        if self.peek() == ']':
            self.take(']')
            return
        index = 0
        while True:
            consume(index)
            index += 1
            if self.peek() == ']':
                self.take(']')
                return
            self.take(',')

    def finish(self):
        if self.peek():
            raise ValueError('trailing JSON data')
        return self.hash.digest.hexdigest()

    def close(self):
        self.input.close()
        self.file.close()


class SqlMap(collections.abc.MutableMapping):
    def __init__(self, index, kind):
        self.index, self.kind = index, kind

    def __getitem__(self, key):
        row = self.index.db.execute('SELECT json FROM records WHERE kind=? AND key=?', (self.kind, key)).fetchone()
        if row is None:
            raise KeyError(key)
        return json.loads(row[0])

    def __setitem__(self, key, value):
        self.index.db.execute('INSERT INTO records VALUES(?,?,?) ON CONFLICT(kind,key) DO UPDATE SET json=excluded.json',
                              (self.kind, key, json.dumps(value, ensure_ascii=False, separators=(',', ':'))))

    def __delitem__(self, key):
        if not self.index.db.execute('DELETE FROM records WHERE kind=? AND key=?', (self.kind, key)).rowcount:
            raise KeyError(key)

    def __len__(self):
        return self.index.db.execute('SELECT count(*) FROM records WHERE kind=?', (self.kind,)).fetchone()[0]

    def __iter__(self):
        for row in self.index.db.execute('SELECT key FROM records WHERE kind=? ORDER BY key', (self.kind,)):
            yield row[0]

    def items(self):
        for key, value in self.index.db.execute('SELECT key,json FROM records WHERE kind=? ORDER BY key', (self.kind,)):
            yield key, json.loads(value)

    def values(self):
        for _, value in self.items():
            yield value


class SqlArray(collections.abc.Sequence):
    def __init__(self, index, kind):
        self.index, self.kind = index, kind

    def __len__(self):
        return self.index.db.execute('SELECT count(*) FROM arrays WHERE kind=?', (self.kind,)).fetchone()[0]

    def __getitem__(self, position):
        if isinstance(position, slice):
            raise TypeError('iterate indexed arrays instead of slicing them')
        if position < 0:
            position += len(self)
        row = self.index.db.execute('SELECT json FROM arrays WHERE kind=? AND position=?', (self.kind, position)).fetchone()
        if row is None:
            raise IndexError(position)
        return json.loads(row[0])

    def __iter__(self):
        for (value,) in self.index.db.execute('SELECT json FROM arrays WHERE kind=? ORDER BY position', (self.kind,)):
            yield json.loads(value)


class Topics(SqlArray):
    def __getitem__(self, position):
        value = super().__getitem__(position)
        value['message_ids'] = SqlArray(self.index, f'topic:{position}')
        return value

    def __iter__(self):
        for position, (raw,) in enumerate(self.index.db.execute('SELECT json FROM arrays WHERE kind=? ORDER BY position', (self.kind,))):
            value = json.loads(raw)
            value['message_ids'] = SqlArray(self.index, f'topic:{position}')
            yield value


class Chunks(SqlMap):
    def __getitem__(self, key):
        super().__getitem__(key)
        return SqlArray(self.index, 'chunk:'+key)

    def items(self):
        for key in self:
            yield key, self[key]


class Index:
    def __init__(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='discord-json-index-')
        self.db = sqlite3.connect(Path(self.temporary.name)/'records.sqlite')
        sqlite_budget.apply(self.db)
        self.db.executescript('''CREATE TABLE records(kind TEXT NOT NULL,key TEXT NOT NULL,json TEXT NOT NULL,PRIMARY KEY(kind,key));
            CREATE TABLE arrays(kind TEXT NOT NULL,position INTEGER NOT NULL,json TEXT NOT NULL,PRIMARY KEY(kind,position));''')
        self._cleanup = weakref.finalize(self, self.cleanup, self.db, self.temporary)
        self.hashes = {}
        self.reserved = False

    @staticmethod
    def cleanup(db, temporary):
        db.close()
        temporary.cleanup()

    def close(self):
        self._cleanup()
        self.db = None

    def mapping(self, kind):
        return SqlMap(self, kind)

    def _map(self, reader, kind):
        def item(key):
            value = reader.value()
            self.db.execute('INSERT INTO records VALUES(?,?,?)', (kind, key, json.dumps(value, ensure_ascii=False,separators=(',', ':'))))
        reader.object(item)
        return SqlMap(self, kind)

    def _array(self, reader, kind):
        reader.array(lambda i: self.db.execute('INSERT INTO arrays VALUES(?,?,?)', (kind, i, json.dumps(reader.value(),ensure_ascii=False,separators=(',', ':')))))
        return SqlArray(self, kind)

    def document(self, path, name):
        reader = Reader(path)
        result = {}
        allowed = {
            'archive': {'manifest','channels','authors','messages','attachments','raw_pages','checkpoints'},
            'plan': {'schema_version','plan_id','revision','archive_hash','grouping_version','destination','categories','identities','topics','exclusions','unresolved','reviewer_edits','assignment_reasons','acknowledgements','target_limits','message_chunks','approval'},
        }
        def field(key):
            if key in result or key not in allowed[name]:
                raise ValueError('duplicate or unknown document field')
            kind = name+'.'+key
            if name == 'archive' and key == 'manifest':
                manifest = {}
                def metadata(key):
                    if key in manifest or key not in {'schema_version','archive_id','guild_id','exporter_version','started_at','completed_at','cutoff','scope','access_observations'}:
                        raise ValueError('duplicate or unknown manifest field')
                    manifest[key] = self._map(reader,'scope') if key=='scope' else self._array(reader,'observations') if key=='access_observations' else reader.value()
                reader.object(metadata)
                result[key] = manifest
            elif key == 'topics':
                def topic(position):
                    value = {}
                    seen = set()
                    def member(key):
                        if key in seen or key not in {'id','channel_id','title','title_origin','message_ids'}:
                            raise ValueError('duplicate or unknown topic field')
                        seen.add(key)
                        if key == 'message_ids':
                            self._array(reader, f'topic:{position}')
                        else:
                            value[key] = reader.value()
                    reader.object(member)
                    self.db.execute('INSERT INTO arrays VALUES(?,?,?)',(kind,position,json.dumps(value,ensure_ascii=False,separators=(',',':'))))
                reader.array(topic)
                result[key] = Topics(self,kind)
            elif key == 'message_chunks':
                def chunks(identifier):
                    self.db.execute('INSERT INTO records VALUES(?,?,?)',(kind,identifier,'true'))
                    self._array(reader,'chunk:'+identifier)
                reader.object(chunks)
                result[key] = Chunks(self,kind)
            elif key in {'channels','authors','messages','attachments','raw_pages','checkpoints','categories','identities','exclusions','assignment_reasons','acknowledgements'}:
                result[key] = self._map(reader,kind)
            elif key in {'unresolved','reviewer_edits'}:
                result[key] = self._array(reader,kind)
            else:
                result[key] = reader.value()
        try:
            with self.db:
                reader.object(field)
                self.hashes[name] = reader.finish()
                if name == 'archive':
                    self.reserved = reader.reserved
            return result
        finally:
            reader.close()


def dump(value, file):
    if isinstance(value, collections.abc.Mapping):
        file.write('{')
        first = True
        for key, item in value.items():
            if not first:
                file.write(',')
            first = False
            file.write(json.dumps(key,ensure_ascii=False)+':')
            dump(item,file)
        file.write('}')
    elif isinstance(value, collections.abc.Sequence) and not isinstance(value,(str,bytes)):
        file.write('[')
        first = True
        for item in value:
            if not first:
                file.write(',')
            first = False
            dump(item,file)
        file.write(']')
    else:
        json.dump(value,file,ensure_ascii=False,separators=(',',':'),allow_nan=False)


def load_small(path, with_hash=False):
    reader = Reader(path)
    try:
        result = reader.value()
        digest = reader.finish()
        return (result,digest) if with_hash else result
    finally:
        reader.close()


def equal(left, right):
    if isinstance(left, collections.abc.Mapping) and isinstance(right, collections.abc.Mapping):
        if len(left) != len(right):
            return False
        return all(key in right and equal(value, right[key]) for key, value in left.items())
    if isinstance(left, collections.abc.Sequence) and not isinstance(left, (str, bytes)):
        return isinstance(right, collections.abc.Sequence) and not isinstance(right, (str, bytes)) and len(left) == len(right) and all(equal(a,b) for a,b in zip(left,right))
    return left == right


def write(path, value):
    with Path(path).open('w', encoding='utf-8') as file:
        dump(value, file)
        file.write('\n')

NATIVE_FIELDS = {'format_version','discourse_schema_revision','archive_hash','approval','counts','category_policy','approved_categories','source_channels','source_attachments','identities','exclusions','accepted_losses','source_cutoff','import_status','files'}
NATIVE_MAPS = {'approved_categories','source_channels','source_attachments','identities','exclusions','accepted_losses'}


def mapped_document(index, path, name, fields, maps):
    reader = Reader(path)
    result = {}
    def field(key):
        if key in result or key not in fields:
            raise ValueError('duplicate or unknown artifact field')
        result[key] = index._map(reader,name+'.'+key) if key in maps else reader.value()
    try:
        with index.db:
            reader.object(field)
            reader.finish()
        return result
    finally:
        reader.close()


def record_map(index, path, name):
    reader = Reader(path)
    try:
        with index.db:
            result = index._map(reader,name)
            reader.finish()
        return result
    finally:
        reader.close()


def raw_page(index, path, digest):
    kind = 'raw:'+digest
    records = index.mapping(kind)
    markers = index.mapping('raw_pages_read')
    if digest in markers:
        return records
    reader = Reader(path)
    def message(_):
        value = reader.value()
        if isinstance(value,dict) and 'id' in value:
            index.db.execute('INSERT INTO records VALUES(?,?,?)',(kind,value['id'],json.dumps(value,ensure_ascii=False,separators=(',',':'))))
    seen = index.mapping('raw_fields:'+digest)
    def field(key):
        if key in seen:
            raise ValueError('duplicate raw page field')
        seen[key] = True
        if key == 'messages':
            reader.array(message)
        elif key in {'threads','members'}:
            reader.array(lambda _: reader.value())
        else:
            reader.value()
    try:
        with index.db:
            if reader.peek() == '[':
                reader.array(message)
            else:
                reader.object(field)
            if reader.finish() != digest:
                raise ValueError('raw source changed during conversion')
            if reader.reserved:
                raise ValueError('raw source contains reserved native placeholder delimiter U+E000')
            markers[digest] = True
        return records
    finally:
        reader.close()
