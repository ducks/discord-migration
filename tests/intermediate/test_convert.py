import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('convert_intermediate',ROOT/'scripts/convert_intermediate.py')
converter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(converter)
BIN = ROOT/'target/debug/discord-migration'

class ConversionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.root = Path(cls.temporary.name)
        cls.bundle = cls.root/'bundle'
        env = dict(os.environ,DISCORD_MIGRATION_FIXTURE_BUNDLE=str(cls.bundle))
        subprocess.run(['cargo','test','--locked','--test','bundle'],cwd=ROOT,env=env,check=True,capture_output=True)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def variant(self, root, edit):
        bundle = root/'bundle'
        shutil.copytree(self.bundle,bundle)
        archive = json.loads((bundle/'archive.json').read_text())
        plan = json.loads((bundle/'plan.json').read_text())
        approval = json.loads((bundle/'approval.json').read_text())
        edit(archive,plan)
        encode = lambda value: json.dumps(value,ensure_ascii=False,separators=(',',':')).encode()
        archive_bytes = encode(archive)
        plan['archive_hash'] = hashlib.sha256(archive_bytes).hexdigest()
        if 'message_chunks' in plan:
            detached = plan.pop('approval')
            plan['approval'] = detached
        plan_bytes = encode(plan)
        approval['plan_hash'] = hashlib.sha256(plan_bytes).hexdigest()
        (bundle/'archive.json').write_bytes(archive_bytes)
        (bundle/'plan.json').write_bytes(plan_bytes)
        (bundle/'approval.json').write_bytes(encode(approval))
        return bundle

    def test_chat_destination_cannot_be_converted_to_forum_posts(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = root/'chat-bundle'
            env = dict(os.environ, DISCORD_MIGRATION_CHAT_BUNDLE=str(bundle))
            subprocess.run(['cargo', 'test', '--locked', '--test', 'chat'], cwd=ROOT, env=env, check=True, capture_output=True)
            with self.assertRaisesRegex(ValueError, 'topics only'):
                converter.convert(bundle, root/'converted', BIN)
            self.assertFalse((root/'converted').exists())

    def test_native_schema_portability_media_hashes_and_large_source_ids(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)/'converted'
            report = converter.convert(self.bundle,output,BIN)
            self.assertEqual(report['counts']['posts'],4)
            self.assertEqual(report['counts']['upload_sources'],1)
            with sqlite3.connect(output/'intermediate.db') as db:
                ids = db.execute('SELECT original_id,typeof(original_id) FROM posts').fetchall()
                self.assertTrue(all(kind=='text' for _,kind in ids))
                self.assertTrue(any(identifier.endswith('18446744073709551615') for identifier,_ in ids))
                self.assertEqual(db.execute('SELECT sum(active),sum(admin),sum(moderator) FROM users').fetchone(),(0,0,0))
                self.assertEqual(db.execute('SELECT count(*) FROM categories WHERE read_restricted=1').fetchone()[0],2)
                data,filename,path,url = db.execute('SELECT data,filename,path,url FROM upload_sources').fetchone()
                self.assertEqual(data,(self.bundle/'attachment.txt').read_bytes())
                self.assertEqual(filename,'original-name.txt')
                self.assertIsNone(path)
                self.assertIsNone(url)
                self.assertEqual(db.execute('SELECT count(*) FROM user_emails').fetchone()[0],0)
                self.assertEqual(db.execute('SELECT count(*) FROM schema_migrations').fetchone()[0],2)
            for name,digest in report['files'].items():
                self.assertEqual(converter.digest_file(output/name),digest)
            moved = Path(tmp)/'moved'
            output.rename(moved)
            with sqlite3.connect(moved/'intermediate.db') as db:
                self.assertEqual(db.execute('SELECT length(data) FROM upload_sources').fetchone()[0],len(data))
            with self.assertRaisesRegex(ValueError,'already exists'):
                converter.convert(self.bundle,moved,BIN)

    def test_chunks_links_code_existing_mapping_and_shared_categories(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first = '18446744073709551612'
            second = '18446744073709551613'
            def edit(archive,plan):
                body = f'<@20> https://discord.com/channels/{archive["manifest"]["guild_id"]}/10/{first}\n'
                code = '```\n<@20>\n```\n'
                archive['messages'][second]['content']['value'] = body+code
                plan['message_chunks'] = {second:[body,code]}
                plan['identities']['20'] = {'kind':'existing','target_user_id':42}
                plan['categories']['11'] = dict(plan['categories']['10'])
            bundle = self.variant(root,edit)
            result = converter.convert(bundle,root/'output',BIN)
            self.assertEqual(result['counts']['posts'],5)
            self.assertEqual(result['counts']['categories'],1)
            self.assertEqual(result['counts']['embed_mentions'],1)
            with sqlite3.connect(root/'output/intermediate.db') as db:
                raw, original = db.execute('SELECT raw,original_raw FROM posts WHERE original_id LIKE ?',('%'+second+':part:2',)).fetchone()
                self.assertTrue(raw.startswith('```\n<@20>\n```'))
                self.assertEqual(original,'```\n<@20>\n```\n')
                self.assertGreater(db.execute('SELECT count(*) FROM embed_links').fetchone()[0],0)
            if os.environ.get('DISCORD_INTERMEDIATE_TEST_OUTPUT'):
                shutil.copytree(root/'output',os.environ['DISCORD_INTERMEDIATE_TEST_OUTPUT'])
            with sqlite3.connect(root/'output/mappings.db') as db:
                self.assertEqual(db.execute('SELECT type,discourse_id FROM ids').fetchone(),(1,42))

    def test_detached_approval_binds_exact_bundle_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            bundle = Path(tmp)/'bundle'
            shutil.copytree(self.bundle,bundle)
            with (bundle/'plan.json').open('ab') as file:
                file.write(b'\n')
            result = subprocess.run([BIN,'validate-bundle','--bundle',bundle],capture_output=True,text=True)
            self.assertNotEqual(result.returncode,0)
            self.assertIn('byte hash mismatch',result.stderr)

    def test_conflicting_shared_category_names_fail_without_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def edit(archive,plan):
                plan['categories']['11']['target_key'] = plan['categories']['10']['target_key']
            bundle = self.variant(root,edit)
            with self.assertRaisesRegex(ValueError,'conflicting approved names'):
                converter.convert(bundle,root/'output',BIN)
            self.assertFalse((root/'output').exists())

    def test_binary_media_streams_across_chunk_boundaries(self):
        for payload in (b'', bytes(range(256))*400):
            with self.subTest(size=len(payload)), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                def edit(archive,plan):
                    item = next(iter(archive['attachments'].values()))
                    item['declared_bytes'] = len(payload)
                    item['status']['bytes'] = len(payload)
                    item['status']['sha256'] = hashlib.sha256(payload).hexdigest()
                    (root/'bundle'/item['status']['path']).write_bytes(payload)
                bundle = self.variant(root,edit)
                converter.convert(bundle,root/'output',BIN)
                with sqlite3.connect(root/'output/intermediate.db') as db:
                    self.assertEqual(db.execute('SELECT data FROM upload_sources').fetchone()[0],payload)

    def test_rejects_corrupt_unapproved_and_reserved_source_without_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            def edit(archive,plan):
                archive['messages']['18446744073709551612']['content']['value'] += '\ue000evil.link.1\ue000'
            bundle = self.variant(root,edit)
            with self.assertRaisesRegex(ValueError,'reserved'):
                converter.convert(bundle,root/'bad',BIN)
            self.assertFalse((root/'bad').exists())
            (bundle/'attachment.txt').write_text('corrupt')
            with self.assertRaises(ValueError):
                converter.convert(bundle,root/'bad',BIN)
            self.assertFalse((root/'bad').exists())
            (bundle/'approval.json').write_text('{}')
            with self.assertRaises(ValueError):
                converter.convert(bundle,root/'bad',BIN)

    def test_native_preparation_binds_database_rows_to_approved_source(self):
        import sys
        sys.path.insert(0,str(ROOT/'scripts'))
        import prepare_native
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            converter.convert(self.bundle,root/'artifact',BIN)
            receipt = prepare_native.prepare(self.bundle,root/'artifact',root/'prepared',BIN)
            self.assertEqual(receipt['plan_hash'],json.loads((self.bundle/'approval.json').read_text())['plan_hash'])
            self.assertIn('native/intermediate.db',receipt['files'])
            # Rehashing a modified artifact cannot reapprove it against the original bundle.
            with sqlite3.connect(root/'artifact/intermediate.db') as db:
                db.execute("UPDATE posts SET raw='changed after approval'")
            manifest = json.loads((root/'artifact/manifest.json').read_text())
            manifest['files']['intermediate.db'] = converter.digest_file(root/'artifact/intermediate.db')
            (root/'artifact/manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError,'native rows differ'):
                prepare_native.prepare(self.bundle,root/'artifact',root/'rejected',BIN)
            self.assertFalse((root/'rejected').exists())

    def test_native_preparation_rejects_rehashed_metadata_and_provenance(self):
        import sys
        sys.path.insert(0,str(ROOT/'scripts'))
        import prepare_native
        for name in ('manifest.json','provenance.json'):
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                converter.convert(self.bundle,root/'artifact',BIN)
                path = root/'artifact'/name
                value = json.loads(path.read_text())
                if name == 'manifest.json':
                    next(iter(value['approved_categories'].values()))['name'] = 'Unapproved'
                else:
                    next(iter(value.values()))['part'] = 999
                path.write_text(json.dumps(value))
                if name == 'provenance.json':
                    manifest_path = root/'artifact/manifest.json'
                    manifest = json.loads(manifest_path.read_text())
                    manifest['files'][name] = converter.digest_file(path)
                    manifest_path.write_text(json.dumps(manifest))
                with self.assertRaisesRegex(ValueError,'differs from approved'):
                    prepare_native.prepare(self.bundle,root/'artifact',root/'prepared',BIN)
                self.assertFalse((root/'prepared').exists())

    def test_native_preparation_checks_blob_bytes_after_rehash(self):
        import sys
        sys.path.insert(0,str(ROOT/'scripts'))
        import prepare_native
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            converter.convert(self.bundle,root/'artifact',BIN)
            with sqlite3.connect(root/'artifact/intermediate.db') as db:
                row, size = db.execute('SELECT rowid,length(data) FROM upload_sources').fetchone()
                with db.blobopen('upload_sources','data',row) as blob:
                    blob.write(b'x'*size)
            manifest = json.loads((root/'artifact/manifest.json').read_text())
            manifest['files']['intermediate.db'] = converter.digest_file(root/'artifact/intermediate.db')
            (root/'artifact/manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError,'native upload bytes differ'):
                prepare_native.prepare(self.bundle,root/'artifact',root/'rejected',BIN)
