import hashlib
import io
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest

sys.path.insert(0,str(Path(__file__).resolve().parents[2]/'scripts'))
import stream_index as stream


class StreamingIndexTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name)
        self.index = stream.Index()

    def tearDown(self):
        self.index.close()
        self.temporary.cleanup()

    def document(self, value, name='plan'):
        path = self.root/(name+'.json')
        path.write_text(json.dumps(value,ensure_ascii=False,separators=(',',':')))
        result = self.index.document(path,name)
        self.assertEqual(self.index.hashes[name],hashlib.sha256(path.read_bytes()).hexdigest())
        output = io.StringIO()
        stream.dump(result,output)
        self.assertEqual(json.loads(output.getvalue()),value)
        self.assertTrue(stream.equal(result,value))
        return result

    def test_nested_collections_are_indexed_without_limiting_aggregate_size(self):
        members = [str(i) for i in range(180000)]
        value = {'topics':[{'id':'t','channel_id':'c','title':'é🐤','title_origin':'native','message_ids':members}],
                 'message_chunks':{'m':['x']*270000},'identities':{str(i):{'kind':'existing','target_user_id':i+1} for i in range(25000)}}
        result = self.document(value)
        self.assertIsInstance(result['topics'][0]['message_ids'],stream.SqlArray)
        self.assertIsInstance(result['message_chunks']['m'],stream.SqlArray)
        self.assertEqual(result['topics'][0]['message_ids'][-1],'179999')
        with self.assertRaises(TypeError):
            result['topics'][0]['message_ids'][:2]
        self.assertEqual(self.index.db.execute('PRAGMA cache_size').fetchone()[0],-8192)
        self.assertEqual(self.index.db.execute('PRAGMA mmap_size').fetchone()[0],0)

    def test_duplicate_records_and_atomic_record_limit_roll_back(self):
        path = self.root/'bad.json'
        for document in ('{"identities":{"x":{},"x":{}}}', '{"topics":[],"topics":[]}',
                         '{"topics":[{"id":"a","id":"b"}]}', '{"identities":{"x":{"name":"'+('x'*stream.MAX_RECORD)+'"}}}'):
            path.write_text(document)
            with self.assertRaises((ValueError,sqlite3.IntegrityError)):
                self.index.document(path,'plan')
            self.assertEqual(self.index.db.execute('SELECT count(*) FROM records').fetchone()[0],0)
            self.assertEqual(self.index.db.execute('SELECT count(*) FROM arrays').fetchone()[0],0)

    def test_numbers_unicode_and_escapes_cross_buffer_boundaries(self):
        path = self.root/'value.json'
        for padding in (16380,16381,16382,16383,16384):
            for number in ('1e+23','-123.456','1.5e-3'):
                path.write_text(' '*padding+number)
                self.assertEqual(stream.load_small(path),float(number))
        value = {'unicode':'é🐤'*9000,'escaped':'\\"\n'*9000,'number':1.5e-3}
        path.write_text(json.dumps(value,ensure_ascii=False))
        self.assertEqual(stream.load_small(path),value)
        for invalid in ('NaN','Infinity','1e999','[1,]','{"a":1,"a":2}','1 2','\u00a01'):
            path.write_text(invalid)
            with self.assertRaises(ValueError):
                stream.load_small(path)

    def test_raw_pages_stream_and_bind_the_consumed_bytes(self):
        path = self.root/'raw.json'
        with path.open('w') as file:
            file.write('[')
            for i in range(25000):
                if i:
                    file.write(',')
                json.dump({'id':str(i),'reactions':[{'emoji':{'name':'é'},'count':2}]},file)
            file.write(']')
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        records = stream.raw_page(self.index,path,digest)
        self.assertEqual(len(records),25000)
        self.assertEqual(records['24999']['id'],'24999')
        path.write_text('[{"id":"changed"}]')
        with self.assertRaisesRegex(ValueError,'changed during conversion'):
            stream.raw_page(self.index,path,'0'*64)
        self.assertEqual(len(self.index.mapping('raw:'+'0'*64)),0)
        path.write_text('[{"id":"x","content":"\\ue000"}]')
        with self.assertRaisesRegex(ValueError,'reserved'):
            stream.raw_page(self.index,path,hashlib.sha256(path.read_bytes()).hexdigest())

    def test_lazy_manifest_comparison_detects_changed_nested_values(self):
        expected = {'approved_categories':{'a':{'name':'One'}},'format_version':1}
        path = self.root/'manifest.json'
        path.write_text(json.dumps(expected))
        actual = stream.mapped_document(self.index,path,'manifest',stream.NATIVE_FIELDS,stream.NATIVE_MAPS)
        self.assertTrue(stream.equal(actual,expected))
        expected['approved_categories']['a']['name'] = 'Changed'
        self.assertFalse(stream.equal(actual,expected))
        expected['approved_categories']['b'] = {'name':'One'}
        self.assertFalse(stream.equal(actual,expected))
