"""Bind a native artifact to its approved bundle before target-side loading."""
import argparse
import contextlib
import hashlib
import itertools
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import tempfile
from convert_intermediate import convert, digest_file
import stream_index
import sqlite_budget

TOKEN = re.compile('\ue000[0-9a-f]{16}\\.(link|mention|upload)\\.')


def normalized(value):
    return TOKEN.sub(lambda match: '\ue000nonce.'+match[1]+'.', value) if isinstance(value, str) else value


def compare_database(actual, expected):
    with contextlib.closing(sqlite3.connect(actual.as_uri()+'?mode=ro', uri=True)) as left, contextlib.closing(sqlite3.connect(expected.as_uri()+'?mode=ro', uri=True)) as right:
        schema = 'SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY type,name'
        for db in (left,right):
            sqlite_budget.apply(db)
        if any(a != b for a,b in itertools.zip_longest(left.execute(schema),right.execute(schema))):
            raise ValueError('native schema differs from approved conversion')
        for (table,) in right.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"):
            quoted = '"'+table.replace('"','""')+'"'
            columns = right.execute('PRAGMA table_info('+quoted+')').fetchall()
            names = [c[1] for c in columns]
            select = ','.join('length(data)' if table == 'upload_sources' and name == 'data' else '"'+name.replace('"','""')+'"' for name in names)
            keys = [c[1] for c in sorted(columns, key=lambda c:c[5]) if c[5]] or names
            order = ','.join('"'+key.replace('"','""')+'"' for key in keys)
            query = f'SELECT {select} FROM {quoted} ORDER BY {order}'
            for a, b in itertools.zip_longest(left.execute(query), right.execute(query)):
                if a is None or b is None or tuple(map(normalized,a)) != tuple(map(normalized,b)):
                    raise ValueError('native rows differ from approved conversion: '+table)
        uploads = right.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='upload_sources'").fetchone()
        for rowid, identifier in right.execute('SELECT rowid,id FROM upload_sources') if uploads else []:
            actual_rowid = left.execute('SELECT rowid FROM upload_sources WHERE id=?',(identifier,)).fetchone()[0]
            def blob_hash(db, row):
                digest = hashlib.sha256()
                with db.blobopen('upload_sources','data',row,readonly=True) as blob:
                    while data := blob.read(65536):
                        digest.update(data)
                return digest.hexdigest()
            if blob_hash(left,actual_rowid) != blob_hash(right,rowid):
                raise ValueError('native upload bytes differ from approved source')


def files(root):
    # scandir yields entries without materializing a directory-sized list.
    with os.scandir(root) as entries:
        for entry in entries:
            if entry.is_symlink():
                raise ValueError('symlink in prepared input')
            path = Path(entry.path)
            if entry.is_dir(follow_symlinks=False):
                yield from files(path)
            elif entry.is_file(follow_symlinks=False):
                yield path
            else:
                raise ValueError('non-regular prepared input')


def copy_tree(source, target):
    target.mkdir(mode=0o700)
    for path in files(source):
        destination = target/path.relative_to(source)
        destination.parent.mkdir(mode=0o700,parents=True,exist_ok=True)
        shutil.copyfile(path,destination)


def prepare(bundle, artifact, output, validator):
    bundle, artifact = bundle.resolve(strict=True), artifact.resolve(strict=True)
    if output.exists():
        raise ValueError('prepared output already exists')
    with tempfile.TemporaryDirectory(prefix='.native-check-',dir=output.parent) as temporary:
        root = Path(temporary)
        expected = convert(bundle,root/'expected',validator)
        index = stream_index.Index()
        actual = stream_index.mapped_document(index,artifact/'manifest.json','actual',stream_index.NATIVE_FIELDS,stream_index.NATIVE_MAPS)
        if not stream_index.equal({k:v for k,v in actual.items() if k != 'files'}, {k:v for k,v in expected.items() if k != 'files'}):
            raise ValueError('native manifest differs from approved conversion')
        if set(actual['files']) != {'intermediate.db','mappings.db','provenance.json'}:
            raise ValueError('native file coverage differs')
        for name, digest in actual['files'].items():
            if digest_file(artifact/name) != digest:
                raise ValueError('native file hash mismatch: '+name)
        for name in ['intermediate.db','mappings.db']:
            compare_database(artifact/name,root/'expected'/name)
        if not stream_index.equal(stream_index.record_map(index,artifact/'provenance.json','actual_provenance'),stream_index.record_map(index,root/'expected/provenance.json','expected_provenance')):
            raise ValueError('native provenance differs from approved source')
        prepared = root/'prepared'
        prepared.mkdir(mode=0o700)
        copy_tree(bundle,prepared/'bundle')
        copy_tree(artifact,prepared/'native')
        # Revalidate the copies, including raw source/media and the native byte hashes.
        import subprocess
        subprocess.run([str(validator),'validate-bundle','--bundle',str(prepared/'bundle')],check=True,capture_output=True)
        for name, digest in actual['files'].items():
            if digest_file(prepared/'native'/name) != digest:
                raise ValueError('native artifact changed during preparation')
        if not stream_index.equal(stream_index.mapped_document(index,prepared/'native/manifest.json','copied',stream_index.NATIVE_FIELDS,stream_index.NATIVE_MAPS),actual):
            raise ValueError('native manifest changed during preparation')
        if stream_index.load_small(prepared/'bundle/approval.json') != actual['approval']:
            raise ValueError('source approval changed during preparation')
        receipt = {'version':1,'plan_hash':actual['approval']['plan_hash'],'archive_hash':actual['archive_hash'],
                   'schema_revision':actual['discourse_schema_revision'],
                   'files':index.mapping('receipt_files')}
        for path in files(prepared):
            receipt['files'][str(path.relative_to(prepared))] = digest_file(path)
        stream_index.write(prepared/'receipt.json',receipt)
        for path in files(prepared):
            if path.is_file():
                with path.open('rb') as file:
                    os.fsync(file.fileno())
        if output.exists():
            raise ValueError("prepared output appeared during conversion")
        os.rename(prepared, output)
    return receipt


if __name__ == '__main__':
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['bundle','artifact','output','validator']:
        parser.add_argument('--'+name, type=Path, required=True)
    args = parser.parse_args()
    try:
        result = prepare(args.bundle,args.artifact,args.output.resolve(),args.validator.resolve())
    except (ValueError,OSError,sqlite3.Error) as error:
        parser.exit(1,str(error)+'\n')
    print(json.dumps({'prepared':str(args.output),'plan_hash':result['plan_hash']}))
