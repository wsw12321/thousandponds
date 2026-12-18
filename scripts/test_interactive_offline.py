"""Opt-in Debian acceptance of the packaged terminal helper. Never use a real home or provider.

Pass four local executables in this order: thousandponds, codex, claude, opencode.
Requires Python 3.11+, OpenSSL and bubblewrap with network namespaces. The child
uses a private localhost HTTPS fixture and a disposable CA. No login or tool
approval prompts are answered. No terminal content is written to disk.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import pty
import re
import secrets
import select
import signal
import socket
import ssl
import subprocess
import sys
import termios
import time


TOOLS = ("thousandponds", "codex", "claude", "opencode")
ROUTES = {"codex": "/v1/responses", "opencode": "/v1/chat/completions", "claude": "/v1/messages"}
MODEL = "fixture"
PROMPT = "PONDS_FIXTURE"
REPLY = "PONDS_OFFLINE_REPLY"


def sandbox():
    if not __debug__:
        raise SystemExit("This probe requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--extra-usr", type=Path, help="trusted, unpacked Debian /usr for missing desktop libraries")
    for tool in TOOLS:
        parser.add_argument(tool, type=Path)
    args = parser.parse_args()
    system = ["--ro-bind", "/usr", "/usr"]
    if args.extra_usr:
        system = ["--overlay-src", str(args.extra_usr.resolve(strict=True)),
                  "--overlay-src", "/usr", "--ro-overlay", "/usr"]
    command = [
        "bwrap", "--die-with-parent", "--new-session", "--unshare-pid", "--unshare-net",
        "--clearenv", *system, "--symlink", "usr/lib", "/lib",
        "--symlink", "usr/lib64", "/lib64", "--symlink", "usr/bin", "/bin",
        "--ro-bind", str(Path(__file__).resolve()), "/probe.py",
        "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--dir", "/etc",
        "--dir", "/work", "--chdir", "/work", "--setenv", "PATH", "/usr/bin:/bin",
        "--setenv", "OPENSSL_CONF", "/dev/null", "--setenv", "HOME", "/work", "--setenv", "LC_ALL", "C.UTF-8",
    ]
    for name in TOOLS:
        file = getattr(args, name).resolve(strict=True)
        if not file.is_file() or not os.access(file, os.X_OK):
            raise SystemExit(f"Expected an installed binary for {name}")
        command.extend(["--ro-bind", str(file), "/tools/" + name])
    subprocess.run(command + ["/usr/bin/python3", "-I", "-B", "-u", "/probe.py", "--isolated"],
                   check=True, timeout=120)


def tls():
    Path("/etc/hosts").write_text("127.0.0.1 localhost ponds.invalid\n")
    Path("leaf.ext").write_text("subjectAltName=DNS:ponds.invalid\nbasicConstraints=CA:FALSE\n")
    for argv in [
        "req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=Fixture -keyout ca.key -out ca.pem -addext basicConstraints=critical,CA:TRUE",
        "req -newkey rsa:2048 -nodes -subj /CN=ponds.invalid -keyout leaf.key -out leaf.csr",
        "x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out leaf.pem -days 1 -extfile leaf.ext",
    ]:
        subprocess.run(["/usr/bin/openssl", *argv.split()], check=True, stderr=subprocess.DEVNULL)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain("leaf.pem", "leaf.key")
    return ctx


def payload(tool, auxiliary):
    if tool == "codex":
        text = '{"title":"Fixture"}' if auxiliary else REPLY
        item = {"id": "msg_1", "type": "message", "role": "assistant", "status": "completed",
                "content": [{"type": "output_text", "text": text, "annotations": []}]}
        base = {"id": "resp_1", "object": "response", "created_at": 1, "model": MODEL}
        usage = {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
        events = [
            {"type": "response.created", "response": dict(base, output=[], status="in_progress")},
            {"type": "response.output_item.done", "output_index": 0, "item": item},
            {"type": "response.completed", "response": dict(base, output=[item], status="completed", usage=usage)},
        ]
        return "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events)
    chunk = {"id": "chatcmpl-offline", "object": "chat.completion.chunk", "created": 1, "model": MODEL}
    delta = {"role": "assistant", "content": "Fixture" if auxiliary else REPLY}
    events = [
        dict(chunk, choices=[{"index": 0, "delta": delta, "finish_reason": None}]),
        dict(chunk, choices=[{"index": 0, "delta": {}, "finish_reason": "stop"}],
             usage={"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}),
    ]
    return "".join(f"data: {json.dumps(e)}\n\n" for e in events) + "data: [DONE]\n\n"


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        server = self.server
        assert server.tool != "claude" and self.path == ROUTES[server.tool]
        assert self.headers.get("Authorization") == "Bearer " + server.key
        assert not self.headers.get("X-Api-Key")
        size = int(self.headers["Content-Length"])
        assert 0 < size < 2**20
        body = json.loads(self.rfile.read(size))
        assert body["model"] == MODEL and body.get("stream") is True
        assert server.key not in str(body)
        auxiliary = not body.get("tools")
        server.calls.append(auxiliary)
        assert len(server.calls) <= 2
        if not auxiliary:
            assert PROMPT in str(body)
        data = payload(server.tool, auxiliary).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(tool, mode, server):
    server.tool, server.calls, server.key = tool, [], secrets.token_hex(32)
    root = Path("/work") / f"{tool}-{mode}"
    root.mkdir(mode=0o700)
    project = root / "项目 folder ; $()"
    project.mkdir()
    env = {"HOME": str(root), "LANG": "C.UTF-8", "TERM": "xterm-256color",
           "PATH": "/tools:/usr/bin:/bin", "SSL_CERT_FILE": "/work/ca.pem"}
    program = "/tools/thousandponds"
    pid, fd = pty.fork()
    if not pid:
        os.chdir(root)
        termios.tcsetwinsize(0, (40, 130))
        os.execve(program, [program, "--native-tui", tool, mode, str(project)], env)
    screen = bytearray()
    status = None
    foreground = False

    def pump(seconds, until=None):
        nonlocal status, foreground
        end = time.monotonic() + seconds
        while time.monotonic() < end and status is None:
            group = os.tcgetpgrp(fd)
            if group > 0 and group != pid:
                try:
                    if not foreground and os.path.samefile(f"/proc/{group}/exe", "/tools/" + tool):
                        # Synthetic CLI in this PID namespace only. Its single-use local token
                        # may be present. The upstream key and endpoint must not be present.
                        for field_name in ("cmdline", "environ"):
                            raw = Path(f"/proc/{group}/{field_name}").read_bytes()
                            assert server.key.encode() not in raw and b"ponds.invalid" not in raw
                        foreground = True
                except FileNotFoundError:
                    pass
            ready = select.select([fd, server], [], [], 0.05)[0]
            if server in ready:
                server.handle_request()
            if fd in ready:
                try:
                    chunk = os.read(fd, 65536)
                except OSError:
                    chunk = b""
                if b"\033[6n" in chunk:
                    os.write(fd, b"\033[1;1R")
                screen.extend(chunk)
                assert len(screen) < 8 * 2**20 and server.key.encode() not in screen
            child, code = os.waitpid(pid, os.WNOHANG)
            if child:
                status = os.waitstatus_to_exitcode(code)
            if until and until.encode() in screen:
                return
        if until:
            assert until.encode() in screen, f"{tool} {mode} missing {until}"

    def field(label, value):
        pump(10, label)
        os.write(fd, value.encode() + b"\r")

    try:
        if mode == "api":
            field("推理 URL", f"https://ponds.invalid:{server.server_port}{ROUTES[tool]}")
            field("准确的模型 ID", MODEL)
        # Only the launcher's own foreground test confirmation, before any CLI starts.
        field("其他输入取消", "yes")
        if mode == "api":
            pump(4, "隐藏输入")
            assert not termios.tcgetattr(fd)[3] & termios.ECHO
            os.write(fd, server.key.encode() + b"\r")
        pump(4)
        assert foreground, f"{tool} {mode} no foreground CLI"
        if tool == "claude" and mode == "login":
            # Fresh login may fail fast offline. Require actual native network failure evidence.
            assert (b"api.anthropic.com" in screen or b"Unable to connect" in screen)
            print("claude login reached offline connection gate")
        else:
            assert status is None and os.tcgetpgrp(fd) != pid
        if tool == "claude" and mode == "api":
            assert b"Welcome" in screen or b"Choose the text style" in screen
        if mode == "api" and tool != "claude":
            text = re.sub(rb"\033\[[0-?]*[ -/]*[@-~]", b"", bytes(screen))
            assert b"Ask" in text and MODEL.encode() in text
            assert not any(w in text.lower() for w in (b"permission required", b"trust this", b"approval required"))
            os.write(fd, PROMPT.encode())
            pump(2, PROMPT)
            pump(0.4)
            os.write(fd, b"\r")
            pump(8, REPLY)
            pump(1.0)
            assert False in server.calls
        else:
            assert not server.calls
        for profile in Path("/tmp").glob("thousandponds-tui-*"):
            for file in profile.rglob("*"):
                if file.is_file() and not file.is_symlink() and file.stat().st_size <= 16 << 20:
                    assert server.key.encode() not in file.read_bytes()
        print(tool, mode, "foreground observed, fixture HTTPS requests", len(server.calls))
    finally:
        if status is None and (tool, mode) == ("opencode", "api"):
            # Exercise a terminal window disappearing during the session.
            os.close(fd)
            end = time.monotonic() + 10
            while time.monotonic() < end:
                child, code = os.waitpid(pid, os.WNOHANG)
                if child:
                    status = os.waitstatus_to_exitcode(code)
                    break
                time.sleep(0.05)
        else:
            if status is None:
                os.kill(pid, signal.SIGTERM)
                pump(10)
            os.close(fd)
        assert status is not None, "terminal helper still running"
        assert not list(Path("/tmp").glob("thousandponds-tui-*")), "temporary profile left behind"
        assert not any((p / "exe").exists() and os.path.samefile(p / "exe", "/tools/" + tool)
                       for p in Path("/proc").glob("[0-9]*")), "orphan CLI or server"


def main():
    if sys.argv[1:] != ["--isolated"]:
        return sandbox()
    if (not __debug__ or socket.if_nameindex() != [(1, "lo")] or
            Path.cwd() != Path("/work") or str(Path(__file__)) != "/probe.py" or Path("/etc/hosts").exists()):
        raise SystemExit("refusing non-isolated environment")
    # No approval can be supplied through a pipe, even when the selection is valid.
    result = subprocess.run(["/tools/thousandponds", "--native-tui", "codex", "login", "/work"],
                            input=b"yes\n", capture_output=True, timeout=5)
    assert result.returncode == 2
    context = tls()
    with http.server.HTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.timeout = 2
        for tool in ("codex", "opencode", "claude"):
            for mode in ("api", "login"):
                exercise(tool, mode, server)


if __name__ == "__main__":
    main()
