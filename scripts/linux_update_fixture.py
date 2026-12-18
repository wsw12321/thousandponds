"""Build disposable AppImages and exercise the desktop updater against loopback HTTPS.

Run on a disposable Linux x86_64 desktop with no other ThousandPonds instance.
The stable endpoint intentionally serves a preview manifest in every mode.
"""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
import os
from pathlib import Path
import secrets
import shutil
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "desktop"
TAURI = DESKTOP / "node_modules/@tauri-apps/cli/tauri.js"
OLD = "0.1.0"
NEW = "0.1.1-preview.1"
ADDRESS = ("127.0.0.1", 38443)
PREFIX = "/wsw12321/thousandponds/releases/download"
MANIFEST = "linux-x86_64.json"
ASSET = f"ThousandPonds_{NEW}_amd64.AppImage"
MODES = ("missing", "bad-signature", "altered", "valid")


def generate(work: Path) -> dict:
    """Use a fresh private temporary directory outside the checkout."""
    if sys.platform != "linux" or os.uname().machine != "x86_64" or os.getuid() == 0:
        raise RuntimeError("Use an ordinary Linux x86_64 desktop account")
    if any(name.startswith(("TAURI_SIGNING_", "THOUSANDPONDS_FIXTURE_")) or name in {
        "THOUSANDPONDS_STABLE_PUBKEY", "THOUSANDPONDS_PREVIEW_PUBKEY",
    } for name in os.environ):
        raise RuntimeError("Refusing preconfigured signing settings")
    if (work.resolve().is_relative_to(ROOT) or work.resolve() != work or
            work.stat().st_uid != os.getuid() or work.stat().st_mode & 0o077 or any(work.iterdir())):
        raise RuntimeError("Expected an empty private directory outside the checkout")
    keys = work / "keys"
    keys.mkdir(mode=0o700)
    password = secrets.token_hex(24)
    (keys / "password").write_text(password, encoding="ascii")
    tools = {"PATH": os.environ["PATH"], "HOME": str(work)}
    for channel in ("stable", "preview"):
        result = subprocess.run(
            ["node", TAURI, "signer", "generate", "--ci", "-p", password, "-w", keys / channel],
            cwd=DESKTOP, env=tools, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        if result.returncode:
            raise RuntimeError("Temporary signer generation failed")

    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=keys, env=tools, check=True,
                       stdin=subprocess.DEVNULL, capture_output=True, timeout=30)

    # Rustls needs a leaf certificate distinct from the test trust anchor.
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-x509", "-days", "1",
            "-subj", "/CN=ThousandPonds fixture CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign", "-out", "ca.pem")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", "server.key",
            "-subj", "/CN=127.0.0.1", "-out", "server.csr")
    (keys / "server.ext").write_text(
        "subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n",
        encoding="ascii",
    )
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-days", "1", "-extfile", "server.ext", "-out", "server.pem")
    return build_env(work)


def build_env(work: Path) -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("TAURI_SIGNING_", "THOUSANDPONDS_"))}
    # The Tauri bundler clears its output directory. Never reuse external bundles.
    env["CARGO_TARGET_DIR"] = str(work / "target")
    for channel in ("stable", "preview"):
        public = (work / "keys" / f"{channel}.pub").read_text(encoding="ascii").strip()
        env[f"THOUSANDPONDS_FIXTURE_{channel.upper()}_PUBKEY"] = public
    env["THOUSANDPONDS_FIXTURE_CA_PEM"] = (work / "keys/ca.pem").read_text(encoding="ascii")
    return env


def build(version: str, work: Path, env: dict) -> Path:
    if version not in (OLD, NEW):
        raise ValueError("Unknown fixture version")
    config = work / "version.json"
    config.write_text(json.dumps({"version": version}), encoding="utf-8")
    name = f"千潭阁_{version}_amd64.AppImage"
    bundle = work / "target/release/bundle/appimage"
    subprocess.run(
        ["node", TAURI, "build", "--ci", "--features", "updater-fixture",
         "--config", config, "--bundles", "appimage", "--", "--locked"],
        cwd=DESKTOP, env=env, check=True,
    )
    (bundle / name).rename(work / name)
    return work / name


def wrong_signature(release, work, preview, public):
    # Keep the real payload hash, signature key id, filename and version.
    # Re-sign the outer document so that only package verification fails.
    envelope = json.loads((preview / MANIFEST).read_bytes())
    raw = json.loads(release.decode(envelope["manifest"]))
    asset = raw["platforms"]["linux-x86_64-appimage"]
    lines = release.decode(asset["signature"]).decode("ascii").splitlines()
    signature = bytearray(release.decode(lines[1]))
    signature[-1] ^= 1
    lines[1] = release.b64(signature)
    asset["signature"] = release.b64(("\n".join(lines) + "\n").encode("ascii"))
    payload = work / "payload.json"
    payload.write_bytes(release.encode(raw))
    envelope["manifest"] = release.b64(payload.read_bytes())
    envelope["signature"] = release.sign(payload, NEW, public)
    (preview / "bad-signature.json").write_bytes(release.encode(envelope))


def prepare(work: Path, old: Path | None = None, new: Path | None = None) -> Path:
    """Build both versions, or use two pre-built fixtures from generate(work)."""
    if old is None and new is None:
        env = generate(work)
        old, new = build(OLD, work, env), build(NEW, work, env)
    if old is None or new is None:
        raise ValueError("Supply both AppImages or neither")
    keys = work / "keys"
    sign_env = {
        "PATH": os.environ["PATH"], "HOME": str(work),
        "TAURI_SIGNING_PRIVATE_KEY": (keys / "preview").read_text(encoding="ascii").strip(),
        "TAURI_SIGNING_PRIVATE_KEY_PASSWORD": (keys / "password").read_text(encoding="ascii"),
    }
    for channel in ("stable", "preview"):
        public = (keys / f"{channel}.pub").read_text(encoding="ascii").strip()
        sign_env[f"THOUSANDPONDS_{channel.upper()}_PUBKEY"] = public

    spec = importlib.util.spec_from_file_location("release", ROOT / "scripts/prepare_release.py")
    release = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(release)
    preview = work / "preview"
    with patch.dict(os.environ, sign_env, clear=True):
        notes = release.read_notes(NEW, "preview")
        try:
            release.prepare(new, preview, NEW, "preview", notes)
        except release.Invalid as exc:
            if str(exc) != "Unexpected updater transport":
                raise
        else:
            raise RuntimeError("The production release gate accepted a local transport")
        release.prepare(new, preview, NEW, "preview", notes, local_fixture=True)
        wrong_signature(release, work, preview, sign_env["THOUSANDPONDS_PREVIEW_PUBKEY"])
    image = work / "ThousandPonds.AppImage"
    with old.open("rb") as src, os.fdopen(os.open(image, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o700), "wb") as dest:
        shutil.copyfileobj(src, dest)
    set_mode(work, "valid")
    return image


def desktop_env(work: Path) -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith(("TAURI_SIGNING_", "THOUSANDPONDS_"))}
    for name in ("APPIMAGE", "APPDIR", "ARGV0", "TARGET_APPIMAGE", "OWD"):
        env.pop(name, None)
    for name in ("HOME", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "TMPDIR"):
        folder = work / name.lower()
        folder.mkdir(mode=0o700, exist_ok=True)
        env[name] = str(folder)
    if not os.access("/dev/fuse", os.R_OK | os.W_OK):
        env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
    return env


def set_mode(work: Path, mode: str):
    if mode not in MODES:
        raise ValueError("Unknown fixture mode")
    temp = work / "mode.tmp"
    temp.write_text(mode, encoding="ascii")
    temp.replace(work / "mode")


def server(work: Path):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            mode = (work / "mode").read_text(encoding="ascii").strip()
            name = MANIFEST
            if self.path == f"{PREFIX}/update-preview/{MANIFEST}" and mode != "missing":
                if mode == "bad-signature":
                    name = "bad-signature.json"
            elif self.path == f"{PREFIX}/v{NEW}/{ASSET}" and mode != "missing":
                name = ASSET
            elif self.path != f"{PREFIX}/update-stable/{MANIFEST}":
                self.send_error(404)
                return
            path = work / "preview" / name
            size = path.stat().st_size
            self.send_response(200)
            self.send_header("Content-Length", str(size))
            self.send_header("Content-Type", "application/octet-stream" if name == ASSET else "application/json")
            self.end_headers()
            with path.open("rb") as data:
                while chunk := data.read(256 * 1024):
                    if mode == "altered" and name == ASSET and data.tell() == size:
                        chunk = chunk[:-1] + bytes([chunk[-1] ^ 1])
                    self.wfile.write(chunk)
                    if name == ASSET:
                        time.sleep(5 * len(chunk) / size)  # Make download progress visible.

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(work / "keys/server.pem", work / "keys/server.key")
    httpd = ThreadingHTTPServer(ADDRESS, Handler)
    httpd.socket = context.wrap_socket(httpd.socket, server_side=True)
    return httpd


def main():
    if not sys.stdin.isatty():
        raise SystemExit("Use an interactive disposable Linux desktop session")
    with TemporaryDirectory(prefix="ponds-linux-", dir=Path.home()) as temp:
        work = Path(temp)
        image = prepare(work)
        with server(work) as httpd:
            Thread(target=httpd.serve_forever, daemon=True).start()
            print(f"Fixture directory {work}. Stable always gets a preview signature.")
            print("Preview starts in valid mode. Close the restarted app and terminals before quitting.")
            process = subprocess.Popen([image], cwd=work, env=desktop_env(work))
            while True:
                mode = input(f"Preview mode ({', '.join(MODES)}) or quit > ").strip()
                if mode in MODES:
                    set_mode(work, mode)
                elif mode == "quit" and process.poll() is not None:
                    break
            httpd.shutdown()


if __name__ == "__main__":
    main()
