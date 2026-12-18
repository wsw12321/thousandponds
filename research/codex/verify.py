"""Offline contract probe for one Linux build. No account or model is involved."""
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess
import sys
import tempfile
from threading import Event, Thread
import uuid


SHA256 = "fd1a66f8a2b9da897fab5da8918ed8fa34c821e16ab15c1ecf3dc82dce89d3f4"
PROMPT = "仅回复本机测试完成。"
ANSWER = "本机测试完成"
MARKER = "synthetic_config_marker"
PRIVATE_ERROR = "fixture_marker_never_show"
DISABLE = """shell_tool shell_snapshot multi_agent goals hooks plugins apps
             browser_use image_generation view_image computer_use code_mode_host
             daemon_auto_start daemon_updates send_message_to_user_async""".split()


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def events(request_fake_tool):
    msg = {"id": "msg_01", "type": "message", "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": ANSWER, "annotations": []}]}
    if request_fake_tool:
        msg = {"id": "fc_1", "type": "function_call", "name": "fixture_unavailable",
               "call_id": "call_1", "arguments": "{}", "status": "completed"}
    response = {"id": "resp_01", "object": "response", "created_at": 1, "model": "fixture"}
    yield {"type": "response.created",
           "response": dict(response, output=[], status="in_progress")}
    yield {"type": "response.output_item.done", "output_index": 0, "item": msg}
    usage = {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    yield {"type": "response.completed",
           "response": dict(response, output=[msg], status="completed", usage=usage)}


def allowed_tools(tools):
    # This one namespace is visible even with all of DISABLE.
    if len(tools) != 1:
        return False
    ns = tools[0]
    return (ns.get("type") == "namespace" and ns.get("name") == "message_user"
            and [(t["type"], t["name"]) for t in ns["tools"]]
            == [("function", "request_user_input")])


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Avoid request bodies, URLs and machine paths in the report.

    def do_POST(self):
        server = self.server
        length = int(self.headers.get("Content-Length", "0"))
        if self.path != "/v1/responses" or not 0 < length <= 2**20:
            return self.send_error(400)
        request = json.loads(self.rfile.read(length))
        data = json.dumps(request, ensure_ascii=False)
        expected = f"Bearer {server.token}" if server.token else None
        if server.mode == "token":
            # The pinned build also sends its own instructions and synthetic local paths.
            server.extra_context = ("/tmp/ponds-codex-" in data and "skill-creator" in data
                                    and request["input"][-1]["content"][0]["text"] == PROMPT)
        if (request.get("model") != "fixture" or request.get("stream") is not True
                or not allowed_tools(request["tools"]) or MARKER in data
                or PROMPT not in data or self.headers.get("Authorization") != expected
                or (server.token and server.token in data)):
            server.invalid = True
            return self.send_error(400)
        server.count += 1
        server.started.set()
        if server.mode in ("cancel", "timeout", "app"):
            server.done.wait(20)
            return
        if server.mode == "error":
            self.send_response(400)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            body = {"error": {"message": PRIVATE_ERROR, "type": "invalid_request_error"}}
            self.wfile.write(json.dumps(body).encode())
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for event in events(server.mode == "unknown_tool" and server.count == 1):
            if server.mode == "truncated" and event["type"] == "response.completed":
                break
            self.wfile.write(f'event: {event["type"]}\ndata: {json.dumps(event)}\n\n'.encode())


@contextmanager
def loopback(mode):
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.mode, server.started, server.done = mode, Event(), Event()
        server.token = secrets.token_hex(32) if mode == "token" else None
        server.count, server.invalid, server.extra_context = 0, False, False
        thread = Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.done.set()
            server.shutdown()
            thread.join()


def options(port):
    settings = [
        'model="fixture"', 'model_provider="fixture"', 'model_providers.fixture.name="Fixture"',
        f'model_providers.fixture.base_url="http://127.0.0.1:{port}/v1"',
        'model_providers.fixture.wire_api="responses"', "model_providers.fixture.request_max_retries=0",
        "model_providers.fixture.stream_max_retries=0", 'approval_policy="never"',
        'web_search="disabled"', "project_doc_max_bytes=0", "analytics.enabled=false",
    ]
    args = ["--strict-config"]
    for item in settings:
        args.extend(["-c", item])
    for feature in DISABLE:
        args.extend(["--disable", feature])
    return args


def expired(*_):
    raise TimeoutError("fixture exceeded deadline")


@contextmanager
def child(binary, args, work, env):
    # The executable is the pinned native build, never a shell or npm wrapper.
    with subprocess.Popen([binary, *args], cwd=work, env=env, start_new_session=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as proc:
        signal.alarm(15)
        try:
            yield proc
        finally:
            signal.alarm(0)
            try:
                os.killpg(proc.pid, 0)
            except ProcessLookupError:
                pass
            else:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait(timeout=3)
                raise RuntimeError("process group needed forced cleanup")


def read_event(proc):
    line = proc.stdout.readline(262145)
    if not line:
        return None
    require(len(line) <= 262144 and line.endswith(b"\n"), "invalid JSONL frame")
    return json.loads(line)


def run_exec(binary, work, env, server, resume=None):
    args = ["exec", "--json", "--sandbox", "read-only", "--ignore-user-config",
            *options(server.server_port)]
    if server.mode != "durable":
        args.append("--ephemeral")
    if server.token:
        args.extend(["-c", 'model_providers.fixture.env_key="PONDS_FIXTURE_TOKEN"'])
    if resume:
        args.extend(["resume", str(uuid.UUID(resume))])
    with child(binary, [*args, "-"], work, env) as proc:
        proc.stdin.write(PROMPT.encode())
        proc.stdin.close()
        if server.mode in ("cancel", "timeout"):
            require(server.started.wait(8), "fixture not called")
            if server.mode == "timeout":
                try:
                    proc.wait(timeout=0.2)
                    raise RuntimeError("expected an unfinished turn")
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGTERM)
            else:
                os.killpg(proc.pid, signal.SIGINT)
        frames = []
        while (frame := read_event(proc)) is not None:
            require(len(frames) < 32, "too many events")
            frames.append(frame)
        status = proc.wait(timeout=3)
        if resume and server.mode == "ephemeral":
            require(status == 1 and not frames, "unexpected ephemeral replay")
            return None

        types = [f["type"] for f in frames]
        require(types[:3] == ["thread.started", "item.completed", "turn.started"]
                and frames[1]["item"]["type"] == "error"
                and frames[1]["item"]["severity"] == "warning", "unexpected preamble")
        thread_id = str(uuid.UUID(frames[0]["thread_id"]))
        if resume:
            require(thread_id == resume, "wrong thread")
        if server.mode in ("cancel", "timeout"):
            require(status == 1 and len(frames) == 3, "interrupt contract changed")
        elif server.mode == "error":
            require(status == 1 and types[3:] == ["error", "turn.failed"]
                    and PRIVATE_ERROR in frames[3]["message"]
                    and PRIVATE_ERROR in frames[4]["error"]["message"], "error contract changed")
        elif server.mode == "truncated":
            require(status == 1 and types[3:] == ["item.completed", "error", "turn.failed"]
                    and frames[3]["item"]["type"] == "agent_message", "truncation contract changed")
        elif server.mode == "unknown_tool":
            # A successful CLI exit here is a product-level rejection.
            require(status == 0 and types[3:] == ["item.completed", "item.completed", "turn.completed"]
                    and frames[3]["item"]["type"] == "tool_call"
                    and frames[3]["item"]["tool"] == "fixture_unavailable"
                    and frames[4]["item"]["text"] == ANSWER, "tool contract changed")
        else:
            require(not server.token or server.token not in json.dumps(frames), "token exposed")
            require(status == 0 and types[3:] == ["item.completed", "turn.completed"]
                    and frames[3]["item"]["type"] == "agent_message"
                    and frames[3]["item"]["text"] == ANSWER
                    and frames[4]["usage"]["input_tokens"] == (2 if resume else 1),
                    "success contract changed")
        return thread_id


def run_app(binary, work, env, server):
    args = ["app-server", "--stdio", "-c", 'sandbox_mode="read-only"', *options(server.server_port)]
    with child(binary, args, work, env) as proc:
        def send(method, params, rid=None):
            msg = {"method": method, "params": params}
            if rid is not None:
                msg["id"] = rid
            proc.stdin.write(json.dumps(msg).encode() + b"\n")
            proc.stdin.flush()

        def receive(wanted):
            found = {}
            for _ in range(64):
                event = read_event(proc)
                require(event and "error" not in event, "app-server request failed")
                require(not ("method" in event and "id" in event), "unexpected server request")
                key = event.get("id", event.get("method"))
                if key in wanted:
                    found[key] = event.get("result", event.get("params"))
                if found.keys() == wanted:
                    return found
            raise RuntimeError("missing app-server response")

        send("initialize", {"clientInfo": {"name": "thousandponds_fixture", "version": "0.1"}}, 1)
        receive({1})
        send("initialized", {})
        send("thread/start", {"model": "fixture", "modelProvider": "fixture", "cwd": str(work),
                              "sandbox": "read-only", "approvalPolicy": "never", "ephemeral": True}, 2)
        thread = receive({2})[2]
        require(thread["sandbox"] == {"type": "readOnly", "networkAccess": False}
                and thread["approvalPolicy"] == "never"
                and thread["thread"]["ephemeral"], "unexpected effective permissions")
        tid = thread["thread"]["id"]
        send("turn/start", {"threadId": tid, "input": [{"type": "text", "text": PROMPT}]}, 3)
        turn_id = receive({3})[3]["turn"]["id"]
        require(server.started.wait(8), "fixture not called")
        send("turn/interrupt", {"threadId": tid, "turnId": turn_id}, 4)
        result = receive({4, "turn/completed"})
        final = result["turn/completed"]
        require(result[4] == {} and final["threadId"] == tid
                and final["turn"]["id"] == turn_id and final["turn"]["status"] == "interrupted",
                "turn not interrupted")
        proc.stdin.close()
        require(proc.wait(timeout=3) == 0, "app-server exit")


def check(binary, mode):
    with tempfile.TemporaryDirectory(dir="/tmp", prefix="ponds-codex-") as name, loopback(mode) as server:
        root = Path(name)
        work, home, tmp = root / "work", root / "home", root / "tmp"
        for folder in (work, home, tmp):
            folder.mkdir(mode=0o700)
        env = {"PATH": "/usr/bin:/bin", "HOME": str(home), "CODEX_HOME": str(home), "TMPDIR": str(tmp)}
        if server.token:
            env["PONDS_FIXTURE_TOKEN"] = server.token
        subprocess.run(["/usr/bin/git", "init", "-q", "--template="], cwd=work, env=env,
                       check=True, timeout=5)
        if mode == "app":
            run_app(binary, work, env, server)
        else:
            # Harmless sentinels. None should reach the fixture provider.
            (work / ".codex").mkdir()
            (work / "AGENTS.md").write_text(MARKER)
            for config in (home, work / ".codex"):
                (config / "config.toml").write_text(f'developer_instructions = "{MARKER}"\n')
            tid = run_exec(binary, work, env, server)
            if mode == "token":
                require(server.extra_context, "request context changed")
            if mode == "ephemeral":
                require(not list(home.rglob("rollout-*.jsonl")) and list(home.glob("*.sqlite")),
                        "ephemeral storage contract changed")
            if mode in ("ephemeral", "durable"):
                run_exec(binary, work, env, server, tid)
        require(not server.invalid and server.count == (2 if mode in ("durable", "unknown_tool") else 1),
                "unexpected requests or permissions")
    require(not root.exists(), "temporary directory still present")
    print(f"PASS {mode} requests={server.count} group=gone directory=removed")


if __name__ == "__main__":
    require(len(sys.argv) == 2, "usage: python3 -I verify.py /absolute/path/to/native/codex")
    binary = Path(sys.argv[1]).resolve(strict=True)
    with binary.open("rb") as source:
        require(hashlib.file_digest(source, "sha256").hexdigest() == SHA256, "unreviewed binary")
    signal.signal(signal.SIGALRM, expired)
    for case in ("ephemeral", "durable", "token", "error", "truncated", "unknown_tool",
                 "cancel", "timeout", "app"):
        check(binary, case)
