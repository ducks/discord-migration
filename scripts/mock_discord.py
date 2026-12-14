#!/usr/bin/env python3
"""Local synthetic Discord HTTP API. Never accepts real credentials."""
import argparse
import copy
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ROOT = Path(__file__).resolve().parent.parent

def create_server(port=0, scenario="normal", history=None, page_size=None, fixture=None, media_data=b"synthetic contents\n"):
    fixture = fixture if fixture is not None else history.fixture if history else json.loads((ROOT / "fixtures/discord/guild.json").read_text())
    page_size = (100 if history else 2) if page_size is None else page_size
    if not 1 <= page_size <= 100:
        raise ValueError("page size must be between 1 and 100")
    denied = history.denied if history else {"12"}
    counts = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if self.path.startswith("/attachments/"):
                self.server.media_requests += 1
                if self.headers.get("Authorization"):
                    self.respond(400, {"message": "Media must not receive bot credentials"})
                    return
                if scenario == "expired-media" and "renewed=1" not in self.path:
                    self.respond(403, {"message": "Expired URL"})
                    return
                if scenario == "missing-media":
                    self.respond(404, {"message": "Attachment unavailable"})
                    return
                # media_data may map an attachment ID to (bytes, content type) for multi-file tests.
                data, media_type = media_data(self.path.split("/")[2]) if callable(media_data) else (media_data, "text/plain")
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream" if scenario == "wrong-mime" else media_type)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data[:5] if scenario == "truncated-media" else data)
                return
            if self.headers.get("Authorization") != "Bot mock-token":
                self.respond(401, {"code": 0, "message": "Only mock-token is accepted"})
                return
            url = urlparse(self.path)
            path = url.path.removeprefix("/api/v10")
            self.server.requests.append(self.path)
            query = parse_qs(url.query)
            if scenario == "interrupt" and path == "/channels/10/messages" and "before" in query:
                self.respond(503, {"message": "Simulated persistent outage", "code": 0})
                return
            counts[path] = counts.get(path, 0) + 1
            if path == "/channels/10/messages" and counts[path] == 1:
                if scenario == "rate-limit":
                    self.respond(429, {"message": "Rate limited", "retry_after": 0.01, "global": True}, {"Retry-After": "0.01"})
                    return
                if scenario == "failure":
                    self.respond(503, {"message": "Temporary failure", "code": 0})
                    return
            if path == "/applications/@me":
                app = copy.deepcopy(fixture["application"])
                if scenario == "no-content":
                    app["flags"] = 0
                self.respond(200, app)
            elif path == "/users/@me":
                self.respond(200, fixture["bot"])
            elif path == "/guilds/1/roles":
                roles = copy.deepcopy(fixture["roles"])
                if scenario == "no-history":
                    roles[0]["permissions"] = str(1 << 10)
                self.respond(200, roles)
            elif path == "/guilds/1/members/99":
                self.respond(200, fixture["member"])
            elif path == "/guilds/1/channels":
                self.respond(200, fixture["channels"])
            elif path == "/guilds/1/threads/active":
                self.respond(200, {"threads": [t for t in fixture["threads"] if not t["thread_metadata"]["archived"]], "members": [], "has_more": False})
            elif path.startswith("/channels/") and path.split("/")[2] in denied:
                self.respond(403, {"code": 50001, "message": "Missing Access"})
            elif path.startswith("/channels/"):
                parts = path.split("/")
                channel_id = parts[2]
                if len(parts) == 3:
                    channel = next((c for c in fixture["channels"] + fixture["threads"] if c["id"] == channel_id), None)
                    self.respond(200 if channel else 404, channel or {"code": 10003, "message": "Unknown Channel"})
                elif len(parts) == 5 and parts[3] == "messages":
                    message = history.message(channel_id, parts[4]) if history else next((m for m in fixture["messages"] if m["id"] == parts[4] and m["channel_id"] == channel_id), None)
                    self.respond(200 if message else 404, self.with_media(message, renewed=True) if message else {"code": 10008, "message": "Unknown Message"})
                elif parts[3:] == ["messages"]:
                    try:
                        before = query.get("before", [str(2**64-1)])[0]
                        limit = int(query.get("limit", ["100"])[0])
                        if not 1 <= limit <= 100 or not before.isdigit() or not 0 < int(before) <= 2**64-1:
                            raise ValueError("invalid pagination")
                    except ValueError:
                        self.respond(400, {"message":"Invalid pagination", "code":50035})
                        return
                    if history:
                        messages = history.messages(channel_id, before, min(page_size, limit))
                    else:
                        messages = [m for m in fixture["messages"] if m["channel_id"] == channel_id and int(m["id"]) < int(before)]
                        messages.sort(key=lambda m: int(m["id"]), reverse=True)
                    self.respond(200, [self.with_media(m) for m in messages[:min(page_size, limit)]])
                elif "archived" in parts:
                    private = parts[-1] == "private"
                    threads = [t for t in fixture["threads"] if t["parent_id"] == channel_id and t["thread_metadata"]["archived"] and (t["type"] == 12) == private]
                    if "before" in query:
                        if "@me" in parts:
                            threads = [t for t in threads if int(t["id"]) < int(query["before"][0])]
                        else:
                            threads = [t for t in threads if t["thread_metadata"]["archive_timestamp"] < query["before"][0]]
                    threads.sort(key=lambda t: t["thread_metadata"]["archive_timestamp"], reverse=True)
                    self.respond(200, {"threads": threads[:1], "members": [], "has_more": len(threads) > 1})
                else:
                    self.respond(404, {"code": 0, "message": "Unimplemented mock route"})
            else:
                self.respond(404, {"code": 0, "message": "Unimplemented mock route"})

        def with_media(self, message, renewed=False):
            message = copy.deepcopy(message)
            for attachment in message["attachments"]:
                attachment["url"] = f"http://127.0.0.1:{self.server.server_port}/attachments/{attachment['id']}/example.txt" + ("?renewed=1" if renewed else "")
            return message

        def respond(self, status, body, headers=None):
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            for name, value in (headers or {}).items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(data)

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.media_requests = 0
    server.request_counts = counts
    server.requests = []
    return server

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--scenario", choices=["normal", "rate-limit", "failure", "no-content", "interrupt", "no-history", "expired-media", "missing-media", "wrong-mime", "truncated-media"], default="normal")
    parser.add_argument("--history", type=Path, help="Generated history.sqlite; opened read-only")
    parser.add_argument("--snapshot", choices=["before", "after"], default="before")
    parser.add_argument("--page-size", type=int)
    args = parser.parse_args()
    if args.history:
        from synthetic_history import History
        history = History(args.history, args.snapshot)
    else:
        history = None
    server = create_server(args.port, args.scenario, history, args.page_size)
    print(f"Mock API: http://127.0.0.1:{server.server_port}/api/v10 (mock-token only)", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
