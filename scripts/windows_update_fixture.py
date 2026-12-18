"""Create isolated Windows updater inputs. Only disposable GitHub runners use them."""
from base64 import b64decode, b64encode
from hashlib import file_digest
import importlib.util
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "desktop"
TAURI = DESKTOP / "node_modules/@tauri-apps/cli/tauri.js"
OLD = "0.1.0"
NEW = "0.1.1-preview.1"


def build(version, out, scratch, env):
    config = scratch / "version.json"
    config.write_text(json.dumps({"version": version}), encoding="utf-8")
    # The ordinary build already fetched the locked dependencies and NSIS tools.
    subprocess.run(
        ["node", TAURI, "build", "--ci", "--features", "updater-fixture",
         "--config", config, "--bundles", "nsis", "--", "--locked", "--offline"],
        cwd=DESKTOP, env=env, check=True,
    )
    name = f"千潭阁_{version}_x64-setup.exe"
    installer = Path(env["CARGO_TARGET_DIR"]) / "release/bundle/nsis" / name
    destination = out / name
    shutil.move(installer, destination)
    return destination


def wrong_installer_signature(manifest, scratch, env):
    # Sign a second test manifest whose installer hash is right but its inner
    # signature is wrong. Preserve the key ID, filename and trusted version.
    envelope = json.loads(manifest.read_bytes())
    raw = json.loads(b64decode(envelope["manifest"], validate=True))
    asset = raw["platforms"]["windows-x86_64-nsis"]
    lines = b64decode(asset["signature"], validate=True).splitlines()
    signature = bytearray(b64decode(lines[1], validate=True))
    signature[-1] ^= 1
    lines[1] = b64encode(signature)
    asset["signature"] = b64encode(b"\n".join(lines) + b"\n").decode()
    payload = scratch / "payload.json"
    payload.write_bytes(json.dumps(raw, ensure_ascii=False).encode())
    subprocess.run(
        ["node", TAURI, "signer", "sign", "--app-version", NEW, payload],
        env=env, cwd=ROOT, check=True, capture_output=True, timeout=120,
    )
    return json.dumps({
        "manifest": b64encode(payload.read_bytes()).decode(),
        "signature": payload.with_suffix(".json.sig").read_text(encoding="ascii").strip(),
    })


def prepare(out, scratch):
    password = secrets.token_hex(24)
    build_env = os.environ.copy()
    names = ("PATH", "SystemRoot", "WINDIR", "ProgramFiles", "TEMP", "TMP", "TMPDIR",
             "HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA")
    sign_env = {name: os.environ[name] for name in names if name in os.environ}
    for channel in ("stable", "preview"):
        key = scratch / channel
        result = subprocess.run(
            ["node", TAURI, "signer", "generate", "--ci", "-p", password, "-w", key],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=DESKTOP,
        )
        if result.returncode:
            raise RuntimeError("Temporary signer generation failed")
        public = key.with_suffix(".pub").read_text(encoding="ascii").strip()
        build_env[f"THOUSANDPONDS_FIXTURE_{channel.upper()}_PUBKEY"] = public
        sign_env[f"THOUSANDPONDS_{channel.upper()}_PUBKEY"] = public

    # Keep the ordinary installer outside the fixture and leave it unchanged.
    original = Path(build_env["CARGO_TARGET_DIR"]) / f"release/bundle/nsis/千潭阁_{OLD}_x64-setup.exe"
    backup = scratch / original.name
    if original.is_file():
        shutil.copyfile(original, backup)
    try:
        build(OLD, out, scratch, build_env)
        new = build(NEW, scratch, scratch, build_env)
    finally:
        if backup.exists():
            shutil.copyfile(backup, original)

    # Only signing subprocesses receive the freshly generated test secret.
    sign_env["TAURI_SIGNING_PRIVATE_KEY"] = (scratch / "preview").read_text(encoding="ascii").strip()
    sign_env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"] = password
    preview = out / "preview"
    spec = importlib.util.spec_from_file_location("release", ROOT / "scripts/prepare_release.py")
    release = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(release)
    # The release CLI has no switch that accepts a fixture. Exercise both checks
    # before signing with the disposable key and never export it to a build.
    with patch.dict(os.environ, sign_env, clear=True):
        notes = release.read_notes(NEW, "preview")
        try:
            release.prepare(new, preview, NEW, "preview", notes)
        except release.Invalid as exc:
            if str(exc) != "Unexpected updater transport":
                raise
        else:
            raise RuntimeError("The release gate accepted a local transport")
        release.prepare(new, preview, NEW, "preview", notes, local_fixture=True)
    print("PASS  Refused the fixture in production and verified local signatures", flush=True)
    # Hash the actual bundled PE. Tauri patches the bundle type before packaging.
    seven = Path(os.environ["ProgramFiles"]) / "7-Zip/7z.exe"
    subprocess.run(
        [seven, "e", "-tnsis", "-y", f"-o{scratch}", "--", new, "thousandponds.exe"],
        cwd=ROOT, stdout=subprocess.DEVNULL, check=True,
    )
    with (scratch / "thousandponds.exe").open("rb") as binary:
        expected = file_digest(binary, "sha256").hexdigest()
    (out / "expected.sha256").write_text(expected, encoding="ascii")

    manifest = preview / "windows-x86_64.json"
    (out / "wrong-signature.json").write_text(
        wrong_installer_signature(manifest, scratch, sign_env), encoding="utf-8",
    )
    stable = out / "stable"
    stable.mkdir()
    shutil.copyfile(manifest, stable / manifest.name)  # Valid preview signature on the wrong channel.
    # Change only the signed contents, leaving a valid envelope and old signature.
    envelope = json.loads(manifest.read_bytes())
    signed = json.loads(b64decode(envelope["manifest"], validate=True))
    signed["notes"] += " altered"
    envelope["manifest"] = b64encode(json.dumps(signed).encode()).decode()
    (out / "tampered.json").write_text(json.dumps(envelope), encoding="utf-8")


if __name__ == "__main__":
    if (sys.platform != "win32" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or os.environ.get("GITHUB_ACTIONS") != "true"):
        raise SystemExit("Disposable Windows GitHub runner required")
    if any(name.startswith(("TAURI_SIGNING_", "THOUSANDPONDS_FIXTURE_")) or name in {
        "THOUSANDPONDS_STABLE_PUBKEY", "THOUSANDPONDS_PREVIEW_PUBKEY",
    } for name in os.environ):
        raise SystemExit("Refusing preconfigured signing settings")
    fixture = Path(os.environ["LOCALAPPDATA"]) / "com.water555.thousandponds/update-fixture"
    fixture.mkdir(parents=True, exist_ok=False)
    with TemporaryDirectory(prefix="ponds-fixture-") as temp:
        prepare(fixture, Path(temp))
