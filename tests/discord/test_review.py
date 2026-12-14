import json
import pathlib
import subprocess
import tempfile
import unittest
import urllib.error
import urllib.parse
import urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[2]
BIN = ROOT / 'target/debug/discord-migration'

class ReviewHTTP(unittest.TestCase):
    def test_auth_origin_revisions_pagination_and_restart(self):
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            plan = root / 'plan.jsonl'
            archive = ROOT / 'fixtures/archive.json'
            subprocess.run([BIN, 'plan', '--archive', archive, '--output', plan], check=True, capture_output=True)
            args = [BIN, 'review', '--archive', archive, '--plan', plan, '--journal', root / 'journal', '--port', '0']
            def start():
                proc = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
                self.addCleanup(lambda: self.stop(proc))
                url = proc.stdout.readline().strip()
                self.assertTrue(url.startswith('http://127.0.0.1:'), url)
                parts = urllib.parse.urlsplit(url)
                return proc, f'{parts.scheme}://{parts.netloc}', urllib.parse.parse_qs(parts.fragment)['token'][0]
            proc, origin, token = start()
            def request(path, body=None, auth=True, source=None, host=None, extra=None):
                headers = {'Authorization': 'Bearer ' + token} if auth else {}
                if source: headers['Origin'] = source
                if host: headers['Host'] = host
                if extra: headers.update(extra)
                if body is not None: headers['Content-Type'] = 'application/json'
                req = urllib.request.Request(origin+path, data=None if body is None else json.dumps(body).encode(), headers=headers)
                try:
                    with urllib.request.urlopen(req, timeout=5) as response: return response.status, response.read(), response.headers
                except urllib.error.HTTPError as error:
                    return error.code, error.read(), error.headers
            self.assertEqual(request('/api/state', auth=False)[0], 401)
            self.assertEqual(request('/api/state', host='attacker.example')[0], 403)
            status, body, headers = request('/api/state')
            self.assertEqual(status, 200)
            self.assertEqual(headers['Cache-Control'], 'no-store')
            state = json.loads(body)
            topic = state['topics'][0]['id']
            rev = state['revision']
            edit = {'revision':rev,'action':{'type':'rename','topic_id':topic,'title':'<script>window.pwned=1</script>'}}
            self.assertEqual(request('/api/action', edit)[0],403)
            self.assertEqual(request('/api/action', edit, source='https://attacker.example')[0],403)
            self.assertEqual(request('/api/action', edit, source=origin)[0],200)
            self.assertEqual(request('/api/action', edit, source=origin)[0],409)
            self.assertEqual(json.loads(request('/api/state?offset=500')[1])['topics'],[])
            self.assertEqual(request('/api/export', {}, source=origin)[0],409)
            code, exported, _ = request('/api/export', {}, source=origin, extra={'X-Plan-Revision':str(rev+1)})
            self.assertEqual(code,200)
            self.assertTrue(pathlib.Path(json.loads(exported)['path']).is_file())
            self.stop(proc)
            proc, origin, token = start()
            recovered=json.loads(request('/api/state')[1])
            self.assertEqual(recovered['revision'],rev+1)
            self.assertEqual(recovered['topics'][0]['title'],edit['action']['title'])
            self.assertIn("script-src 'self'",request('/')[2]['Content-Security-Policy'])
            self.assertNotIn(b'innerHTML',request('/app.js')[1])

    @staticmethod
    def stop(proc):
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
        for pipe in (proc.stdout,proc.stderr):
            if pipe: pipe.close()
