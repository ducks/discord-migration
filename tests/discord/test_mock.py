import importlib.util
import json
from pathlib import Path
import threading
import unittest
from urllib.request import Request, urlopen
from urllib.error import HTTPError
import jsonschema

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("mock_discord", ROOT / "scripts/mock_discord.py")
mock = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mock)
API = json.loads((ROOT / "vendor/discord/openapi.json").read_text())


def validate_schema(name, instance):
    schema = {"$ref": "#/components/schemas/" + name, "components": API["components"]}
    jsonschema.Draft202012Validator(schema, format_checker=jsonschema.FormatChecker()).validate(instance)

class ContractTests(unittest.TestCase):
    def test_fixture_matches_official_data_schemas(self):
        f = json.loads((ROOT / "fixtures/discord/guild.json").read_text())
        for key, name in [("application", "PrivateApplicationResponse"), ("bot", "UserResponse"), ("member", "GuildMemberResponse")]:
            validate_schema(name, f[key])
        for key, name in [("roles", "GuildRoleResponse"), ("channels", "GuildChannelResponse"), ("threads", "ThreadResponse"), ("messages", "MessageResponse")]:
            for obj in f[key]:
                validate_schema(name, obj)
        broken = dict(f["messages"][0])
        del broken["timestamp"]
        with self.assertRaises(jsonschema.ValidationError):
            validate_schema("MessageResponse", broken)

    def test_http_pagination_rate_limit_and_auth(self):
        server = mock.create_server(scenario="rate-limit")
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        base = f"http://127.0.0.1:{server.server_port}/api/v10"
        def get(path, token="mock-token"):
            with urlopen(Request(base+path, headers={"Authorization": "Bot " + token}), timeout=2) as response:
                return json.load(response)
        try:
            with self.assertRaises(HTTPError) as error:
                get("/channels/10/messages")
            self.assertEqual(error.exception.code, 429)
            first = get("/channels/10/messages?limit=100")
            second = get("/channels/10/messages?limit=100&before=" + first[-1]["id"])
            self.assertEqual([m["id"] for m in first + second], ["103", "102", "101", "100"])
            for message in first + second:
                validate_schema("MessageResponse", message)
            self.assertEqual(get("/channels/10/messages?before=100"), [])
            with self.assertRaises(HTTPError) as error:
                get("/channels/12/messages")
            self.assertEqual(error.exception.code, 403)
            with self.assertRaises(HTTPError) as error:
                get("/users/@me", "not-the-mock-token")
            self.assertEqual(error.exception.code, 401)
        finally:
            server.shutdown()
            server.server_close()
            worker.join()


class ExportTests(unittest.TestCase):
    def export(self, scenario, root, channels='["10", "11"]', extra=()):
        import subprocess
        server = mock.create_server(scenario=scenario)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        config = root / "scope.toml"
        config.write_text('guild_id = "1"\nchannel_ids = ' + channels + '\n')
        try:
            result = subprocess.run([str(ROOT / "target/debug/discord-migration"), "export", "--scope", str(config), "--archive", str(root / "archive"), "--mock-api", f"http://127.0.0.1:{server.server_port}/api/v10", *extra], capture_output=True, text=True, timeout=20)
            return result, server.requests
        finally:
            server.shutdown()
            server.server_close()
            worker.join()

    def test_live_client_exports_threads_and_resumes_without_duplicates(self):
        import tempfile
        import sqlite3
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            interrupted, requests = self.export("interrupt", root)
            self.assertNotEqual(interrupted.returncode, 0)
            db = sqlite3.connect(root / "archive/archive.sqlite")
            self.assertEqual(db.execute("SELECT count(*) FROM records WHERE kind='message'").fetchone()[0], 2)
            self.assertEqual(db.execute("SELECT cursor FROM jobs WHERE id='channels/10/messages'").fetchone()[0], '102')
            db.close()
            result, requests = self.export("normal", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            a = json.loads((root / "archive/archive.json").read_text())
            self.assertEqual(len(a["messages"]), 8)
            self.assertEqual(a["messages"]["102"]["reply_to"], "100")
            self.assertEqual(a["messages"]["103"]["content"], {"state": "available", "value": ""})
            self.assertTrue(a["channels"]["31"]["archived"])
            self.assertIn('32', a['channels'])
            self.assertIn('34', a['channels'])
            for thread_id in ['30', '31', '33', '34']:
                thread = a['channels'][thread_id]
                self.assertEqual(thread['audience'], a['channels'][thread['parent_id']]['audience'])
            self.assertNotEqual(a['channels']['32']['audience'], a['channels']['10']['audience'])
            self.assertIsNotNone(a["manifest"]["completed_at"])
            self.assertTrue(next(r for r in requests if '/channels/10/messages' in r).endswith('before=102'))
            # Simulate a crash after terminal-page commit but before publishing the manifest.
            db = sqlite3.connect(root / "archive/archive.sqlite")
            manifest = json.loads(db.execute("SELECT json FROM records WHERE kind='meta' AND id='manifest'").fetchone()[0])
            manifest["completed_at"] = None
            db.execute("UPDATE records SET json=? WHERE kind='scope' AND id='10'", (json.dumps({"state": "partial", "reason": "interrupted finalization"}),))
            db.execute("UPDATE records SET json=? WHERE kind='meta' AND id='manifest'", (json.dumps(manifest),))
            db.commit()
            db.close()
            result, requests = self.export("normal", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(any('/messages' in r for r in requests))
            recovered = json.loads((root / "archive/archive.json").read_text())
            self.assertEqual(recovered["manifest"]["scope"]["10"]["state"], "complete")
            first = (root / "archive/archive.json").read_bytes()
            result, requests = self.export("normal", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse(any('/messages' in r for r in requests))
            self.assertEqual(first, (root / "archive/archive.json").read_bytes())

    def test_permission_recovery_resumes_inaccessible_channels(self):
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            denied, _ = self.export("no-history",root)
            self.assertEqual(denied.returncode,0,denied.stderr)
            restored, _ = self.export("normal",root)
            self.assertEqual(restored.returncode,0,restored.stderr)
            archive = json.loads((root/"archive/archive.json").read_text())
            self.assertEqual(len(archive['messages']),8)
            self.assertTrue(all(value['state']=='complete' for value in archive['manifest']['scope'].values()))
            self.assertIsNotNone(archive['manifest']['completed_at'])

    def test_client_handles_retry_and_missing_access_without_empty_success(self):
        import tempfile
        for scenario in ["rate-limit", "failure", "no-content", "no-history"]:
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                result, requests = self.export(scenario, root)
                if scenario == "no-content":
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Message Content", result.stderr)
                    self.assertFalse((root / "archive").exists())
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    a = json.loads((root / "archive/archive.json").read_text())
                    if scenario == "no-history":
                        self.assertEqual(a["messages"], {})
                        self.assertIsNone(a["manifest"]["completed_at"])
                        self.assertEqual(a["manifest"]["scope"]["10"]["state"], "inaccessible")
                    else:
                        self.assertEqual(len(a["messages"]), 8)
                        self.assertGreaterEqual(sum(r.startswith('/api/v10/channels/10/messages') for r in requests), 4)
        with tempfile.TemporaryDirectory() as directory:
            result, _ = self.export("normal", Path(directory), '["12"]')
            self.assertEqual(result.returncode, 0, result.stderr)
            a = json.loads((Path(directory)/"archive/archive.json").read_text())
            self.assertEqual(a["manifest"]["scope"]["12"]["state"], "inaccessible")
            self.assertIsNone(a["manifest"]["completed_at"])

    def test_media_download_refresh_missing_and_budget(self):
        import tempfile
        import hashlib
        import subprocess
        for scenario, extra, expected in [
            ("normal", (), "downloaded"),
            ("expired-media", (), "downloaded"),
            ("missing-media", (), "missing"),
            ("wrong-mime", (), "missing"),
            ("normal", ("--max-file-bytes", "1"), "excluded"),
            ("normal", ("--max-total-bytes", "1"), "excluded"),
            ("normal", ("--metadata-only",), "pending"),
        ]:
            with self.subTest(scenario=scenario, extra=extra), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                result, requests = self.export(scenario, root, extra=extra)
                self.assertEqual(result.returncode, 0, result.stderr)
                a = json.loads((root / "archive/archive.json").read_text())
                media = a["attachments"]["40"]["status"]
                self.assertEqual(media["state"], expected, media)
                if expected == "downloaded":
                    data = (root / "archive" / media["path"]).read_bytes()
                    self.assertEqual(data, b"synthetic contents\n")
                    self.assertEqual(hashlib.sha256(data).hexdigest(), media["sha256"])
                    checked = subprocess.run([str(ROOT / "target/debug/discord-migration"), "validate", "--archive", str(root/"archive/archive.json"), "--objects", str(root/"archive")], capture_output=True)
                    self.assertEqual(checked.returncode, 0, checked.stderr)
                    if scenario == "expired-media":
                        self.assertTrue(any('/channels/10/messages/103' in r for r in requests))

    def test_interrupted_download_stays_pending_and_can_resume(self):
        import tempfile
        import sqlite3
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            result, _ = self.export("truncated-media", root)
            self.assertNotEqual(result.returncode, 0)
            db = sqlite3.connect(root / "archive/archive.sqlite")
            attachment = json.loads(db.execute("SELECT json FROM records WHERE kind='attachment' AND id='40'").fetchone()[0])
            db.close()
            self.assertEqual(attachment["status"]["state"], "pending")
            self.assertEqual(list((root/"archive/objects").iterdir()), [])
            result, _ = self.export("normal", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            a = json.loads((root/"archive/archive.json").read_text())
            self.assertEqual(a["attachments"]["40"]["status"]["state"], "downloaded")

if __name__ == "__main__":
    unittest.main()
