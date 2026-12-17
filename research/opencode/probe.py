"""Linux x64 OpenCode v2.6.1 contract probe. No accounts, shared service or model required."""
import argparse
import base64
import ctypes
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import secrets
import select
import signal
import subprocess
import tempfile
import threading
import time
import urllib.parse


SHA256 = "25c545e46011ddbed9db0bd66c6fd5da406548572e51c74e4b918ed1f02761e6"
RUN = ["run", "--standalone", "--format", "json", "--model", "fixture/test",
       "--title", "offline", "--archived"]
DISCOVERY = {"/ollama/api/tags", "/vllm/health", "/lmstudio/api/v1/models"}
PROMPT = "请整理本周事项。\n--auto 只是输入文字"
MARKER = "must-not-be-in-the-prompt"
CANARY = "synthetic-" + secrets.token_hex(16)


def environment(root, port):
    origin = f"http://127.0.0.1:{port}"
    # Policy controls model selection. Independently redirect built-in local discovery.
    providers = {name: {"settings": {"baseURL": f"{origin}/{name}/v1"}}
                 for name in ("lmstudio", "vllm", "ollama")}
    providers["fixture"] = {
        "package": "@opencode/ai/providers/openai-compatible",
        "env": ["PROBE_KEY"], "settings": {"baseURL": origin + "/v1"},
        "models": {"test": {"modelID": "test"}},
    }
    denied = ("provider.use", "tool.use", "mcp.use", "plugin.use", "skill.use",
              "websearch.use", "integration.use", "integration.connect")
    config = {
        "model": "fixture/test", "update": "disable", "snapshots": False,
        "providers": providers,
        "permissions": [{"action": "*", "resource": "*", "effect": "deny"}],
        "policies": [{"action": a, "resource": "*", "effect": "deny"} for a in denied]
        + [{"action": a, "resource": "fixture", "effect": "allow"}
           for a in ("provider.use", "integration.use")],
    }
    env = {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "HOME": str(root / "home"),
           "TMPDIR": str(root / "tmp"), "XDG_RUNTIME_DIR": str(root),
           "OPENCODE_DB": str(root / "probe.db"), "PROBE_KEY": CANARY,
           "OPENCODE_CONFIG_DIR": str(root / "config/opencode"),
           "OPENCODE_CONFIG_CONTENT": json.dumps(config),
           "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1",
           "NO_PROXY": "127.0.0.1,localhost"}
    for key in ("CACHE", "STATE", "CONFIG", "DATA"):
        env[f"XDG_{key}_HOME"] = str(root / key.lower())
    for flag in ("AUTOUPDATE", "MODELS_FETCH", "PROJECT_CONFIG", "FREE_MODELS",
                 "FILEWATCHER", "FFF", "CLAUDE_CODE", "GZIP"):
        env["OPENCODE_DISABLE_" + flag] = "1"
    return env


class Gateway(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # Never echo headers, bodies or upstream errors.

    def do_GET(self):
        self.server.discovery.add(self.path)
        self.send_error(404)

    def do_POST(self):
        size = int(self.headers.get("Content-Length", 0))
        if (self.path != "/v1/chat/completions" or not 0 < size <= 1_048_576
                or self.headers.get("Authorization") != "Bearer " + CANARY):
            self.server.invalid = True
            return self.send_error(400)
        body = json.loads(self.rfile.read(size))
        self.server.requests.append(body)
        case = self.server.case
        if case != "acp" or body["messages"][-1]["content"] == PROMPT:
            self.server.entered.set()
        if case in ("cancel", "timeout", "crash", "acp"):
            self.server.release.wait(20)
            return
        if not self.server.ready.wait(10):
            return self.send_error(400)
        if case == "retry" and len(self.server.requests) == 1:
            self.send_response(429)
            self.send_header("Retry-After", "1")
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"limited"}}')
            return
        if case == "auth":
            # Deliberately reflect a synthetic token to measure leakage in CLI-owned files.
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"error": {"message": "Unauthorized " + CANARY}}).encode())
            return
        if len(self.server.requests) > 2:
            return self.send_error(400)
        delta, reason = {"role": "assistant", "content": "测试通过"}, "stop"
        if case == "denied" and len(self.server.requests) == 1:
            call = {"name": "read", "arguments": json.dumps({"filePath": "unread.txt"})}
            delta = {"role": "assistant", "tool_calls": [
                {"index": 0, "id": "call_probe", "type": "function", "function": call}]}
            reason = "tool_calls"
        chunk = {"id": "chatcmpl-test", "object": "chat.completion.chunk", "created": 1, "model": "test"}
        events = [
            dict(chunk, choices=[{"index": 0, "delta": delta, "finish_reason": None}]),
            dict(chunk, choices=[{"index": 0, "delta": {}, "finish_reason": reason}],
                 usage={"prompt_tokens": 7, "completion_tokens": 2, "total_tokens": 9}),
        ]
        stream = "".join(f"data: {json.dumps(e)}\n\n" for e in events) + "data: [DONE]\n\n"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(stream.encode())))
        self.end_headers()
        self.wfile.write(stream.encode())


def private_service(proc):
    # The private server can be in a separate process group. Use a stable pidfd.
    children = subprocess.check_output(["/usr/bin/ps", "--ppid", str(proc.pid), "-o", "pid="])
    for pid in map(int, children.split()):
        path = Path(f"/proc/{pid}/cmdline")
        if (path.exists() and os.path.samefile(f"/proc/{pid}/exe", f"/proc/{proc.pid}/exe")
                and path.read_bytes().split(b"\0")[1:5] == [b"serve", b"--stdio", b"--port", b"0"]):
            assert os.getpgid(pid) != os.getpgid(proc.pid)
            return pid, os.pidfd_open(pid)
    raise AssertionError("missing standalone server")


def check_exit(child):
    pid, fd = child
    try:
        if not select.select([fd], [], [], 6)[0]:
            signal.pidfd_send_signal(fd, signal.SIGKILL)
            raise AssertionError("private server survived client exit")
        try:
            os.waitpid(pid, 0)  # Reap if adopted after an abrupt client exit.
        except ChildProcessError:
            pass
    finally:
        os.close(fd)


def read_json(proc):
    if not select.select([proc.stdout], [], [], 12)[0]:
        raise TimeoutError("no protocol reply")
    line = proc.stdout.readline(262144)
    assert line.endswith(b"\n")
    return json.loads(line)


def acp(proc, cwd, mock):
    def send(method, params, number=None):
        frame = {"jsonrpc": "2.0", "method": method, "params": params}
        if number is not None:
            frame["id"] = number
        proc.stdin.write(json.dumps(frame).encode() + b"\n")
        proc.stdin.flush()

    def result(number):
        for _ in range(100):
            reply = read_json(proc)
            if reply.get("id") == number:
                return reply["result"]
            assert "id" not in reply  # Never approve an unexpected server request.
        raise AssertionError("excessive notifications")

    send("initialize", {"protocolVersion": 1, "clientCapabilities": {}}, 1)
    hello = result(1)
    assert hello["protocolVersion"] == 1 and hello["agentCapabilities"]["loadSession"]
    send("session/new", {"cwd": str(cwd), "mcpServers": []}, 2)
    sid = result(2)["sessionId"]
    send("session/prompt", {"sessionId": sid, "prompt": [{"type": "text", "text": PROMPT}]}, 3)
    assert mock.entered.wait(10)
    send("session/cancel", {"sessionId": sid})
    assert result(3)["stopReason"] == "cancelled"


def serve(proc, password):
    ready = urllib.parse.urlsplit(read_json(proc)["url"])
    assert ready.scheme == "http" and ready.hostname == "127.0.0.1" and ready.port
    basic = base64.b64encode(("opencode:" + password).encode()).decode()
    for headers, status in [({}, 401), ({"Authorization": "Basic " + basic}, 200)]:
        connection = http.client.HTTPConnection("127.0.0.1", ready.port, timeout=5)
        try:
            connection.request("GET", "/api/info", headers=headers)
            assert connection.getresponse().status == status
        finally:
            connection.close()


def exercise(binary, root, mock, case, session=None):
    mock.case, mock.requests, mock.discovery, mock.invalid = case, [], set(), False
    mock.entered, mock.release = threading.Event(), threading.Event()
    mock.ready = threading.Event()
    env = environment(root, mock.server_port)
    cwd = root / "work"
    if case == "serve":
        env["OPENCODE_PASSWORD"] = secrets.token_urlsafe(32)
        args = ["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"]
    elif case == "acp":
        args = ["acp"]
    else:
        args = RUN + (["--session", session] if session else [])
    child = None
    with subprocess.Popen([binary, *args], cwd=cwd, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0,
                          start_new_session=True) as proc:
        try:
            if case == "serve":
                serve(proc, env["OPENCODE_PASSWORD"])
            elif case == "acp":
                acp(proc, cwd, mock)
                child = private_service(proc)
            else:
                text = "继续整理" if session else PROMPT
                proc.stdin.write(text.encode())
                proc.stdin.close()
                proc.stdin = None
                assert mock.entered.wait(15)
                child = private_service(proc)
                mock.ready.set()
                if case in ("cancel", "timeout", "crash"):
                    if case == "timeout":
                        try:
                            proc.wait(timeout=0.25)
                            raise AssertionError("expected a blocked response")
                        except subprocess.TimeoutExpired:
                            proc.terminate()
                    else:
                        proc.send_signal(signal.SIGINT if case == "cancel" else signal.SIGKILL)
            stdout, stderr = proc.communicate(timeout=15)
        finally:
            mock.release.set()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)
            if child:
                check_exit(child)

    code = proc.returncode
    print(f"{case:8} exit={code:3} POST={len(mock.requests)}", end="  ", flush=True)
    assert code == {"auth": 1, "timeout": 143, "cancel": 130, "crash": -9}.get(case, 0)
    assert not mock.invalid and mock.discovery <= DISCOVERY
    for request in mock.requests:
        assert not request.get("tools") and request["model"] == "test"
        assert MARKER not in str(request) and CANARY not in str(request)
    if case in ("acp", "serve", "cancel", "timeout", "crash"):
        print("closed")
        return
    assert mock.discovery == DISCOVERY
    events = [json.loads(line) for line in stdout.splitlines()]
    sid = events[0]["sessionID"]
    assert sid.startswith("ses_") and all(e["sessionID"] == sid for e in events)
    assert len(mock.requests) == (2 if case in ("denied", "retry") else 1)
    user_messages = [m["content"] for m in mock.requests[0]["messages"] if m["role"] == "user"]
    assert user_messages == ([PROMPT, "继续整理"] if session else [PROMPT])
    types = [e["type"] for e in events]
    if case == "auth":
        assert types == ["step_start", "error"]
        assert events[1]["error"]["type"] == "provider.auth"
        assert CANARY.encode() in stdout
        assert CANARY.encode() in (root / "probe.db").read_bytes()
        assert CANARY.encode() in (root / "data/opencode/log/opencode.log").read_bytes()
    else:
        assert CANARY.encode() not in stdout + stderr
        if case == "denied":
            assert types[:3] == ["step_start", "tool_use", "step_finish"]
            assert events[1]["part"]["state"]["status"] == "error"
            assert events[2]["part"]["reason"] == "tool-calls"
        if case == "retry":
            assert types == ["step_start", "retry", "text", "step_finish"]
            assert events[1]["attempt"] == 2 and events[1]["error"]["status"] == 429
        else:
            assert types[-3:] == ["step_start", "text", "step_finish"]
        assert events[-2]["part"]["text"] == "测试通过" and events[-1]["part"]["reason"] == "stop"
    print(" → ".join(types))
    return sid


def main(binary):
    if not __debug__ or os.path.lexists("/etc/opencode"):
        raise RuntimeError("requires assertions and a clean Linux runner without managed OpenCode config")
    with binary.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != SHA256:
            raise RuntimeError("requires the pinned @opencode/cli-linux-x64 2.6.1 executable")
    # Collect adopted children in the simulated parent-crash test (Linux PR_SET_CHILD_SUBREAPER).
    if ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) != 0:
        raise RuntimeError("cannot supervise orphaned children")
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as mock:
        threading.Thread(target=mock.serve_forever, daemon=True).start()
        try:
            for case in ("success", "denied", "auth", "retry", "cancel", "timeout", "crash", "serve", "acp"):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    for name in ("home", "tmp", "work"):
                        (root / name).mkdir(mode=0o700)
                    # Any loading of this workspace's config would break the test.
                    (root / "work/opencode.json").write_text("invalid json")
                    (root / "work/AGENTS.md").write_text(MARKER)
                    (root / "work/unread.txt").write_text(MARKER)
                    if case == "success":
                        def inspect(*args):
                            return subprocess.check_output([binary, *args], cwd=root / "work",
                                                           env=environment(root, mock.server_port),
                                                           timeout=10).decode()
                        assert inspect("--version").strip() == "opencode v2.6.1"
                        help_text = inspect("run", "--help")
                        assert all(flag in help_text for flag in ("--standalone", "--format", "--archived"))
                    sid = exercise(binary, root, mock, case)
                    if case == "success":
                        assert exercise(binary, root, mock, "resume", sid) == sid
                        assert exercise(binary, root, mock, "fresh") != sid
                assert not root.exists()
        finally:
            mock.shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    main(parser.parse_args().binary.resolve(strict=True))
