import importlib.util
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import unittest
from urllib.request import Request, urlopen
from urllib.error import HTTPError
from test_mock import mock, validate_schema, ROOT

spec = importlib.util.spec_from_file_location('history', ROOT/'scripts/synthetic_history.py')
history = importlib.util.module_from_spec(spec)
spec.loader.exec_module(history)

class HistoryTests(unittest.TestCase):
    def test_seeded_snapshots_schema_truth_and_indexed_pagination(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            first = history.generate(root/'first', 220, 17)
            second = history.generate(root/'second', 220, 17)
            self.assertEqual(first, second)
            with sqlite3.connect(root/'first/history.sqlite') as a, sqlite3.connect(root/'second/history.sqlite') as b:
                self.assertEqual(list(a.iterdump()), list(b.iterdump()))
                for (raw,) in a.execute('SELECT json FROM messages'):
                    message = json.loads(raw)
                    validate_schema('MessageResponse', message)
                    self.assertNotIn('topic', message)
                    self.assertNotIn('change', message)
                plan = a.execute('EXPLAIN QUERY PLAN SELECT json FROM messages WHERE snapshot=? AND channel=? AND id_key<? ORDER BY id_key DESC LIMIT ?', ('before','10',history.id_key(str(2**64-1)),100)).fetchall()
                self.assertTrue(any('INDEX' in row[3] for row in plan), plan)
                self.assertFalse(any('SCAN messages' in row[3] for row in plan), plan)
            self.assertFalse((root/'first/history.sqlite.partial').exists())
            before = history.History(root/'first/history.sqlite')
            with before.connect() as readonly:
                with self.assertRaises(sqlite3.OperationalError):
                    readonly.execute('DELETE FROM messages')
            seen = []
            cursor = str(2**64-1)
            while True:
                page = before.messages('10',cursor,7)
                if not page:
                    break
                seen.extend(m['id'] for m in page)
                cursor = page[-1]['id']
            self.assertEqual(len(seen),len(set(seen)))
            self.assertEqual(seen,sorted(seen,key=int,reverse=True))
            self.assertIn('32',history.History(root/'first/history.sqlite','after').denied)
            with sqlite3.connect(root/'second/history.sqlite') as db:
                db.execute("UPDATE metadata SET json='2' WHERE key='format_version'")
            with self.assertRaisesRegex(ValueError,'unsupported'):
                history.History(root/'second/history.sqlite')

    def test_real_export_resume_and_second_snapshot_preserve_observed_changes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            history.generate(root/'source',240,3)
            def export(snapshot, destination, scenario='normal'):
                store = history.History(root/'source/history.sqlite',snapshot)
                server = mock.create_server(history=store,scenario=scenario,page_size=7)
                worker = threading.Thread(target=server.serve_forever,daemon=True)
                worker.start()
                try:
                    base = f'http://127.0.0.1:{server.server_port}/api/v10'
                    # Requests use the same real sockets as the exporter; invalid limits fail explicitly.
                    with self.assertRaises(HTTPError) as bad:
                        urlopen(Request(base+'/channels/10/messages?limit=101',headers={'Authorization':'Bot mock-token'}),timeout=5)
                    self.assertEqual(bad.exception.code,400)
                    return subprocess.run([str(ROOT/'target/debug/discord-migration'),'export','--scope',str(root/'source/scope.toml'),'--archive',str(destination),'--mock-api',base],capture_output=True,text=True,timeout=45)
                finally:
                    server.shutdown()
                    server.server_close()
                    worker.join()
            interrupted = export('before',root/'before','interrupt')
            self.assertNotEqual(interrupted.returncode,0)
            resumed = export('before',root/'before')
            self.assertEqual(resumed.returncode,0,resumed.stderr)
            final = export('after',root/'after')
            self.assertEqual(final.returncode,0,final.stderr)
            before = json.loads((root/'before/archive.json').read_text())
            after = json.loads((root/'after/archive.json').read_text())
            self.assertEqual(len(before['messages']),248)
            self.assertNotEqual(after['manifest']['scope']['32']['state'],'complete')
            self.assertFalse(any(m['channel_id']=='32' for m in after['messages'].values()))
            with sqlite3.connect(root/'source/history.sqlite') as db:
                truth = dict(db.execute('SELECT id,change FROM truth'))
            observed_edits = [identifier for identifier,m in before['messages'].items() if identifier in after['messages'] and m['content']!=after['messages'][identifier]['content']]
            self.assertTrue(observed_edits)
            self.assertTrue(all(truth[i]=='edited' for i in observed_edits))
            missing = set(before['messages'])-set(after['messages'])
            self.assertTrue(any(truth.get(i)=='absent' for i in missing))
            self.assertTrue(any(before['messages'][i]['channel_id']=='32' for i in missing))
            self.assertTrue(set(after['messages'])-set(before['messages']))
