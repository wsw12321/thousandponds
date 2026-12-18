"""Linux contract probe for unmodified Claude Code 2.1.351. No model account."""
import argparse
import ctypes
import hashlib
import json
import os
import platform
import signal
import subprocess
import tempfile
import threading
import time
from contextlib import suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BINARY_SHA256 = "cfd667c3c11e5d8678bc2230a69553bd3941332fb163b201dca7187584440850"
TOKEN = "fixture-key-never-a-real-credential"
MARKER = "FIXTURE_NOT_IN_CONTEXT"
REPLY = "本机测试完成"
SANDBOX = {"sandbox": {"enabled": True, "failIfUnavailable": True,
                       "autoAllowBashIfSandboxed": False, "allowUnsandboxedCommands": False}}
FLAGS = ["--restricted", "--safe-mode", "--disable-slash-commands", "--tools", "",
         "--strict-mcp-config", "--disallowedTools", "mcp__*", "--no-chrome",
         "--permission-mode", "dontAsk", "--permission-prompts", "none",
         "--settings", json.dumps(SANDBOX), "--system-prompt", "只回答给出的测试问题。", "-p"]


def check(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def sse(model, ask_for_read):
    block = {"type": "text", "text": ""}
    delta = {"type": "text_delta", "text": REPLY}
    if ask_for_read:
        block = {"type": "tool_use", "id": "toolu_local", "name": "Read", "input": {}}
        delta = {"type": "input_json_delta", "partial_json": '{"file_path":"test.txt"}'}
    message = {"id": "msg_local", "type": "message", "role": "assistant", "content": [],
               "model": model, "stop_reason": None, "stop_sequence": None,
               "usage": {"input_tokens": 1, "output_tokens": 0}}
    events = [
        {"type": "message_start", "message": message},
        {"type": "content_block_start", "index": 0, "content_block": block},
        {"type": "content_block_delta", "index": 0, "delta": delta},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": "tool_use" if ask_for_read
                                              else "end_turn", "stop_sequence": None},
         "usage": {"output_tokens": 1}},
        {"type": "message_stop"},
    ]
    return "".join(f'event: {e["type"]}\ndata: {json.dumps(e)}\n\n' for e in events).encode()


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass  # Never print headers, bodies, paths or the CLI diagnostic.

    def send_error(self, code, *_):
        self.server.bad_request = True
        super().send_error(code)

    def do_POST(self):
        run = self.server
        size = int(self.headers.get("Content-Length", 0))
        if (self.path != "/v1/messages?beta=true" or not 0 < size <= 524288
                or self.headers.get("x-api-key") != TOKEN or self.headers.get("authorization")):
            self.send_error(403)
            return
        data = json.loads(self.rfile.read(size))
        wire = json.dumps(data, ensure_ascii=False)
        if (TOKEN in wire or MARKER in wire or data.get("tools") != []
                or data.get("stream") is not True or len(run.requests) >= 2):
            self.send_error(400)
            return
        run.requests.append(data["messages"])
        run.started.set()
        if run.case in ("cancel", "timeout"):
            run.release.wait(15)
            return
        if run.case == "unauthorized":
            body = json.dumps({"type": "error", "error": {
                "type": "authentication_error", "message": "Rejected " + TOKEN}}).encode()
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
        else:
            request_read = run.case in ("disabled_read", "turn_limit") and len(run.requests) == 1
            body = sse(data["model"], request_read)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def terminate(proc):
    with suppress(ProcessLookupError):
        os.killpg(proc.pid, signal.SIGTERM)
    try:
        return proc.communicate(timeout=3)
    except subprocess.TimeoutExpired:
        with suppress(ProcessLookupError):
            os.killpg(proc.pid, signal.SIGKILL)
        return proc.communicate(timeout=3)


def reap_group(pgid):
    # The CLI can exit before reaping socat. Container PID 1 need not reap it.
    for sig in (signal.SIGTERM, signal.SIGKILL):
        with suppress(ProcessLookupError):
            os.killpg(pgid, sig)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            with suppress(ChildProcessError):
                while os.waitpid(-pgid, os.WNOHANG)[0]:
                    pass
            try:
                os.killpg(pgid, 0)
            except ProcessLookupError:
                return
            time.sleep(0.02)
    raise RuntimeError("process group still exists")


def invoke(exe, args, env, cwd, server):
    with subprocess.Popen([exe, *args], env=env, cwd=cwd, start_new_session=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as proc:
        try:
            if server.case in ("cancel", "timeout"):
                proc.stdin.write(b"Only reply with the fixture response.")
                proc.stdin.close()
                proc.stdin = None
                check(server.started.wait(10), "stalled request did not reach loopback")
                if server.case == "timeout":
                    try:
                        proc.wait(timeout=0.2)
                    except subprocess.TimeoutExpired:
                        pass
                    else:
                        raise RuntimeError("timeout did not fire")
                output, diag = terminate(proc)
            else:
                output, diag = proc.communicate("仅回复本机测试完成。 @test.txt".encode(), timeout=15)
        finally:
            if proc.poll() is None:
                terminate(proc)
            server.release.set()
            reap_group(proc.pid)
        check(len(output) + len(diag) < 262144, "unexpected fixture size")
        return proc.returncode, [json.loads(line) for line in output.splitlines()], diag


def exercise(cli, work, home, path, case, resume=None):
    stream = case in ("stream", "disabled_read", "missing_dependency_stream", "turn_limit")
    args = [*FLAGS, "--output-format", "stream-json" if stream else "json"]
    args += ["--max-turns", "2" if case == "disabled_read" else "1"]
    if stream:
        args += ["--verbose"]
        if case != "turn_limit":
            args += ["--include-partial-messages"]
    if case not in ("saved", "resumed", "expired"):
        args.append("--no-session-persistence")
    if resume:
        args += ["--resume", resume]
    with ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server:
        server.case, server.requests, server.bad_request = case, [], False
        server.started, server.release = threading.Event(), threading.Event()
        address = f"http://127.0.0.1:{server.server_port}"
        (work / ".mcp.json").write_text(json.dumps({"mcpServers": {"fixture": {
            "type": "http", "url": address + "/forbidden"}}}))
        env = {"HOME": str(home), "TMPDIR": str(home), "CLAUDE_CONFIG_DIR": str(home),
               "PATH": path, "ANTHROPIC_BASE_URL": address, "DISABLE_AUTOUPDATER": "1",
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
               "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1",
               "CLAUDE_CODE_MAX_RETRIES": "0", "CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES": "0",
               "CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE": "1",
               "HTTP_PROXY": address, "HTTPS_PROXY": address, "NO_PROXY": "127.0.0.1"}
        if case != "signed_out":
            args.append("--bare")
            if case == "bare_without_key":
                env["CLAUDE_CODE_OAUTH_TOKEN"] = "fixture-only-never-an-account"
            else:
                env["ANTHROPIC_API_KEY"] = TOKEN
        thread = threading.Thread(target=server.serve_forever, args=(0.03,), daemon=True)
        thread.start()
        try:
            code, events, diag = invoke(cli, args, env, work, server)
        finally:
            server.shutdown()
            thread.join()
        check(not server.bad_request, "unexpected route, credentials, context or tool exposure")
        n = len(server.requests)
        result = next((e for e in events if e["type"] == "result"), {})
        report = {"exit": code, "requests": n, "raw_contains_test_key":
                  TOKEN in json.dumps(events) or TOKEN.encode() in diag}
        fields = ("type", "subtype", "is_error", "terminal_reason", "api_error",
                  "api_error_status", "startup_failure_reason", "stop_reason", "num_turns")
        report.update({k: result[k] for k in fields if k in result})
        if result:
            report["permission_denials_count"] = len(result.get("permission_denials", []))
        if stream and case != "missing_dependency_stream":
            init = next(e for e in events if e.get("subtype") == "init")
            report["init"] = {k: init[k] for k in ("tools", "mcp_servers", "permissionMode",
                                                 "sandbox_enabled", "apiKeySource")}
            report["events"] = ["/".join(filter(None, (e["type"], e.get("subtype")
                                or e.get("event", {}).get("type")))) for e in events]
            check(init.get("skills") == [] and init.get("slash_commands") == []
                  and init.get("apiKeySource") == "ANTHROPIC_API_KEY", "unexpected sources")
            check(init["tools"] == init["mcp_servers"] == [] and init["sandbox_enabled"]
                  and init["permissionMode"] == "dontAsk", "unexpected init")
        line = json.dumps(report, ensure_ascii=False)
        check(TOKEN not in line and MARKER not in line, "unsafe report")
        print(case, line, flush=True)
        if case in ("cancel", "timeout"):
            check(n == 1 and code in (143, -15, -9) and not result, "unexpected stop")
        elif case in ("bare_without_key", "signed_out"):
            check(n == 0 and code != 0 and result.get("api_error") == "no_credential",
                  "unexpected credential fallback")
        elif case == "missing_dependency_json":
            check(n == 0 and code != 0 and b"sandbox required but unavailable" in diag,
                  "sandbox did not fail closed")
        elif case == "missing_dependency_stream":
            check(n == 0 and code != 0 and result.get("startup_failure_reason")
                  == "sandbox_required_unavailable", "sandbox did not fail closed")
        elif case == "expired":
            check(n == 0 and code != 0, "non-persistent session was resumed")
        elif case == "turn_limit":
            check(n == 1 and code != 0 and result.get("is_error")
                  and result.get("subtype") == "error_max_turns", "turn limit ignored")
        elif case == "unauthorized":
            check(n == 1 and code != 0 and result.get("is_error")
                  and result.get("api_error_status") == 401, "401 mishandled")
        else:
            check(n == (2 if case == "disabled_read" else 1) and code == 0
                  and result.get("subtype") == "success" and result.get("is_error") is False
                  and result.get("terminal_reason") == "completed" and result.get("result") == REPLY
                  and not report["raw_contains_test_key"], "invalid success")
            if case == "resumed":
                check(any(m["role"] == "assistant" for m in server.requests[0]),
                      "session context missing")
            if case == "disabled_read":
                check(any(b.get("type") == "tool_result" and b.get("is_error")
                          for m in server.requests[1] if isinstance(m["content"], list)
                          for b in m["content"]), "disabled tool was not refused")
        return result.get("session_id")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--socat-dir", type=Path, help="trusted Debian socat directory")
    opts = parser.parse_args()
    check(platform.system() == "Linux" and platform.machine() == "x86_64"
          and not Path("/etc/claude-code").exists(), "use a clean unmanaged Linux x86_64 VM")
    # Linux PR_SET_CHILD_SUBREAPER applies only to this dedicated test process.
    check(ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0, "cannot reap CLI descendants")
    cli = opts.cli.resolve(strict=True)
    with cli.open("rb") as source:
        check(hashlib.file_digest(source, "sha256").hexdigest() == BINARY_SHA256,
              "unexpected CLI build")
    path = "/usr/bin:/bin"
    if opts.socat_dir:
        path += ":" + str(opts.socat_dir.resolve(strict=True))
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp)
        work, home, empty = root / "work", root / "home", root / "empty"
        for directory in (work, home, empty, work / ".claude"):
            directory.mkdir(mode=0o700)
        (work / "test.txt").write_text(MARKER)
        (work / "CLAUDE.md").write_text(MARKER)
        for settings in (work / ".claude/settings.json", work / ".claude/settings.local.json",
                         home / "settings.json"):
            settings.write_text(json.dumps({"model": MARKER}))
        version = subprocess.check_output([cli, "--version"], env={"HOME": str(home),
                                          "PATH": path, "CLAUDE_CONFIG_DIR": str(home)},
                                          cwd=work, timeout=5).decode().strip()
        check(version == "2.1.351 (Claude Code)", "unexpected CLI version")
        print(version)
        exercise(cli, work, home, str(empty), "missing_dependency_json")
        exercise(cli, work, home, str(empty), "missing_dependency_stream")
        session = exercise(cli, work, home, path, "json")
        check(session, "session id absent")
        exercise(cli, work, home, path, "expired", session)
        for scenario in ("stream", "bare_without_key", "signed_out", "unauthorized",
                         "disabled_read", "turn_limit", "cancel", "timeout"):
            exercise(cli, work, home, path, scenario)
        session = exercise(cli, work, home, path, "saved")
        check(session, "saved session id absent")
        exercise(cli, work, home, path, "resumed", session)
    check(not root.exists(), "temporary files survived")
    print("PASS: synthetic loopback cases only")


if __name__ == "__main__":
    main()
