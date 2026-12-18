"""Verify the pinned Linux app-server against a local synthetic Responses gateway.

Usage: python3 -IB research/codex/agent_probe.py /absolute/path/to/codex
No login, personal configuration, real API key or external model is involved.
"""
import hashlib
from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import secrets
import signal
import sys
import tempfile
from threading import Thread

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify


MODEL = "third-party/DeepSeek-V3.2"
BASE = "/custom/provider/v1"
TOOL = "list_children"
RESULT = '{"children":[]}'


class Provider(verify.Fixture):
    def do_POST(self):
        server = self.server
        size = int(self.headers.get("Content-Length", "0"))
        if (self.path != BASE + "/responses" or not 0 < size <= 2**20
                or self.headers.get_all("Authorization") != [f"Bearer {server.token}"]):
            return self.send_error(400)
        raw = self.rfile.read(size)
        request = json.loads(raw)
        last = request["input"][-1]
        if (server.token.encode() in raw or request["model"] != MODEL
                or request["stream"] is not True or server.count >= 2
                or not any(t.get("name") == TOOL for t in request["tools"])):
            return self.send_error(400)
        if server.count == 0:
            if last["role"] != "user" or last["content"][0]["text"] != verify.PROMPT:
                return self.send_error(400)
        elif (last["type"] != "function_call_output" or last["call_id"] != "call_1"
              or last["output"] != RESULT):
            return self.send_error(400)
        server.count += 1
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in verify.events(server.count == 1):
            if "response" in event:
                event["response"]["model"] = MODEL
            if event["type"] == "response.output_item.done" and server.count == 1:
                event["item"]["name"] = TOOL
            self.wfile.write(f'event: {event["type"]}\ndata: {json.dumps(event)}\n\n'.encode())


def exercise(proc):
    def send(**msg):
        proc.stdin.write(json.dumps(msg).encode() + b"\n")
        proc.stdin.flush()

    send(id=1, method="initialize", params={
        "clientInfo": {"name": "thousandponds_fixture", "version": "0.1"},
        "capabilities": {"experimentalApi": True},
    })
    thread_id = turn_id = None
    called = answered = False
    for _ in range(128):
        msg = verify.read_event(proc)
        verify.require(msg and "error" not in msg, "app-server call failed")
        method, p = msg.get("method"), msg.get("params", {})
        if method and "id" in msg:
            verify.require(method == "item/tool/call" and not called
                           and p["tool"] == TOOL and p["arguments"] == {}
                           and p["threadId"] == thread_id and p["turnId"] == turn_id
                           and p["callId"] == "call_1", "unexpected tool request")
            called = True
            send(id=msg["id"], result={"success": True, "contentItems": [
                {"type": "inputText", "text": RESULT}]})
        elif not method and msg.get("id") == 1:
            send(method="initialized", params={})
            send(id=2, method="thread/start", params={
                "model": MODEL, "modelProvider": "fixture", "sandbox": "read-only",
                "approvalPolicy": "never", "ephemeral": True,
                "dynamicTools": [{"type": "function", "name": TOOL, "description": "列出下级",
                                  "inputSchema": {"type": "object", "properties": {}}}],
            })
        elif not method and msg.get("id") == 2:
            config = msg["result"]
            verify.require(config["model"] == MODEL and config["thread"]["ephemeral"]
                           and config["approvalPolicy"] == "never"
                           and config["sandbox"] == {"type": "readOnly", "networkAccess": False},
                           "unexpected thread settings")
            thread_id = config["thread"]["id"]
            send(id=3, method="turn/start", params={"threadId": thread_id, "input": [
                {"type": "text", "text": verify.PROMPT}]})
        elif not method and msg.get("id") == 3:
            turn_id = msg["result"]["turn"]["id"]
        elif method == "item/completed" and p["item"]["type"] == "agentMessage":
            answered = called and p["item"]["text"] == verify.ANSWER
        elif method == "turn/completed":
            verify.require(answered and p["threadId"] == thread_id and p["turn"]["id"] == turn_id
                           and p["turn"]["status"] == "completed", "unexpected turn outcome")
            proc.stdin.close()
            verify.require(proc.wait(timeout=3) == 0, "app-server exit failed")
            return
    raise RuntimeError("missing turn completion")


def main():
    verify.require(len(sys.argv) == 2, "supply one native executable")
    binary = Path(sys.argv[1]).resolve(strict=True)
    with binary.open("rb") as source:
        verify.require(hashlib.file_digest(source, "sha256").hexdigest() == verify.SHA256,
                       "unexpected executable digest")
    signal.signal(signal.SIGALRM, verify.expired)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.token, server.count = secrets.token_hex(32), 0
        work, home, tmp = [Path(folder) / name for name in ("work", "home", "tmp")]
        for path in (work, home, tmp):
            path.mkdir(mode=0o700)
        env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "CODEX_HOME": str(home),
               "TMPDIR": str(tmp), "PONDS_FIXTURE_TOKEN": server.token}
        options = verify.options(server.server_port)
        options[options.index('model="fixture"')] = f'model="{MODEL}"'
        root = f'http://127.0.0.1:{server.server_port}'
        options[options.index(f'model_providers.fixture.base_url="{root}/v1"')] = (
            f'model_providers.fixture.base_url="{root}{BASE}"')
        args = ["app-server", "--stdio", "-c", 'sandbox_mode="read-only"', *options,
                "-c", 'model_providers.fixture.env_key="PONDS_FIXTURE_TOKEN"']
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            with verify.child(binary, args, work, env) as proc:
                exercise(proc)
        finally:
            server.shutdown()
            thread.join()
        verify.require(server.count == 2, "expected one tool and one follow-up")
    print("PASS Codex 0.178.0 custom path, synthetic Bearer key, third-party model ID, dynamic tool, 2 requests")


if __name__ == "__main__":
    try:
        main()
    except Exception:
        sys.exit("FAIL Codex app-server compatibility probe (check the pinned Linux executable and protocol)")
