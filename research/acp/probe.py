"""Exercise ACP v1 initialize only, in a disposable Linux test account directory."""
import argparse
import json
import os
from pathlib import Path
import selectors
import signal
import subprocess
import tempfile
import time

HELLO = {
    "jsonrpc": "2.0", "id": 1, "method": "initialize",
    "params": {"protocolVersion": 1, "clientCapabilities": {},
               "clientInfo": {"name": "thousandponds-probe", "version": "0.1.0"}},
}


def receive(stream):
    data = b""
    deadline = time.monotonic() + 20
    with selectors.DefaultSelector() as reader:
        reader.register(stream, selectors.EVENT_READ)
        while len(data) < 262144:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not reader.select(remaining):
                raise TimeoutError("initialize timed out")
            chunk = os.read(stream.fileno(), 16384)
            if not chunk:
                raise EOFError("agent exited before initialize")
            data += chunk
            if b"\n" in data:
                return json.loads(data.split(b"\n", 1)[0])
    raise ValueError("agent response too large")


def probe(command):
    with tempfile.TemporaryDirectory() as home:
        (Path(home) / "codex").mkdir(mode=0o700)
        env = {"PATH": os.environ["PATH"], "HOME": home, "TMPDIR": home,
               "CODEX_HOME": home + "/codex", "CLAUDE_CONFIG_DIR": home + "/claude",
               "XDG_CONFIG_HOME": home + "/config", "XDG_DATA_HOME": home + "/data",
               "XDG_CACHE_HOME": home + "/cache", "XDG_STATE_HOME": home + "/state",
               "XDG_RUNTIME_DIR": home, "OPENCODE_DISABLE_MODELS_FETCH": "1",
               "OPENCODE_DISABLE_AUTOUPDATE": "1", "DISABLE_TELEMETRY": "1",
               "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        with subprocess.Popen(command, env=env, cwd=home, start_new_session=True,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as proc:
            try:
                proc.stdin.write(json.dumps(HELLO).encode() + b"\n")
                proc.stdin.flush()
                response = receive(proc.stdout)
                if response.get("id") != 1 or response.get("jsonrpc") != "2.0":
                    raise ValueError("unexpected ACP reply")
                if "error" in response:
                    raise RuntimeError(f"initialize error code {response['error'].get('code')}")
                result = response["result"]
                if result["protocolVersion"] != 1:
                    raise ValueError("unexpected ACP protocol")
                caps = result["agentCapabilities"]
                proc.stdin.close()
                exit_code = proc.wait(timeout=10)
                if exit_code != 0:
                    raise RuntimeError(f"nonzero exit: {exit_code}")
                return {"protocolVersion": 1,
                        "loadSession": caps.get("loadSession", False),
                        "sessionCapabilities": sorted(
                            k for k, v in caps.get("sessionCapabilities", {}).items()
                            if v is not None),
                        "exit": exit_code}
            finally:
                # Limit cleanup to the group created for this invocation.
                try:
                    os.killpg(proc.pid, signal.SIGTERM)
                    time.sleep(0.5)
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("bin_dir", type=Path, help="npm node_modules/.bin")
    parser.add_argument("opencode", type=Path, help="OpenCode 2.6.1 executable")
    args = parser.parse_args()
    for name, cmd in [
        ("codex-acp", [args.bin_dir.absolute() / "codex-acp"]),
        ("claude-agent-acp", [args.bin_dir.absolute() / "claude-agent-acp"]),
        ("opencode", [args.opencode.absolute(), "acp"]),
    ]:
        print(name, json.dumps(probe(cmd)), flush=True)
