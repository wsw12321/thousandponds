"""Exercise the real signing and independent verification path with simulated packages only."""
import importlib.util
import os
import hashlib
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("sign", Path(__file__).with_name("preview_sign.py"))
sign = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sign)
c, release = sign.common, sign.release
VERSION = "0.1.1-preview.1"
TOOL = None
if "--tool" in sys.argv:
    i = sys.argv.index("--tool")
    TOOL = Path(sys.argv[i+1]).absolute()
    del sys.argv[i:i+2]


def temporary_key(root, name):
    # Known non-secret fixture password. No production key or input is accepted.
    key = root / name
    cmd = "require(process.argv[1]).run(process.argv.slice(2),'tauri',e=>{if(e)process.exit(1)})"
    proc = subprocess.run([shutil.which("node"), "-e", cmd, TOOL / "tauri.node", "signer", "generate",
                           "--ci", "-p", "local-fixture-only", "-w", key],
                          cwd=root, env=release.tool_env(), stdin=subprocess.DEVNULL,
                          capture_output=True, timeout=120)
    if proc.returncode != 0:
        raise ValueError("Cannot generate a disposable key")
    return key.with_suffix(".pub").read_text("ascii").strip(), key.read_text("ascii").strip()


class Preview(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.source = subprocess.check_output(["git", "rev-parse", "HEAD"], env=release.tool_env(),
                                              cwd=c.ROOT).decode().strip()
        self.inputs = self.root / "packages"
        self.output = self.root / "checked"
        header = bytearray(80)
        header[:11] = b"\x7fELF\x02\x01\x01\x00AI\x02"
        header[16:20] = b"\x03\x00\x3e\x00"
        for platform, data in {"linux": header, "windows": b"MZ synthetic package",
                               "local-linux": b"\x1f\x8b\x08mock", "local-windows": b"PK\x03\x04mock"}.items():
            (self.inputs / platform).mkdir(parents=True)
            (self.inputs / platform / (platform + ".bin")).write_bytes(data)

    def receipts(self):
        for p in c.PACKAGES:
            item = c.receipt(self.inputs / p / (p + ".bin"), p, VERSION, self.source)
            os.environ[p.upper().replace("-", "_") + "_RECEIPT"] = release.encode(item).decode()
        return sign.checked_inputs(self.inputs, VERSION, self.source)

    def test_verified_inputs_are_exact(self):
        with patch.dict(os.environ, release.tool_env(), clear=True):
            self.receipts()
            for k in ("version", "channel", "source", "platform", "size", "sha256", "notes_sha256", "keys_sha256"):
                entry = c.strict_json(os.environ["LINUX_RECEIPT"])
                entry[k] = "changed"
                with patch.dict(os.environ, {"LINUX_RECEIPT": release.encode(entry).decode()}):
                    with self.assertRaises(ValueError):
                        sign.checked_inputs(self.inputs, VERSION, self.source)
            path = self.inputs / "local-windows/local-windows.bin"
            old = path.read_bytes()
            for invalid in (old + b"changed", b"MZ desktop", b""):
                path.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    sign.checked_inputs(self.inputs, VERSION, self.source)
            path.write_bytes(old)
            (self.inputs / "linux" / "preload.js").write_bytes(b"")
            with self.assertRaises(ValueError):
                sign.checked_inputs(self.inputs, VERSION, self.source)

    def test_four_packages_but_only_two_updater_manifests(self):
        self.assertEqual(list(c.PACKAGES), ["windows", "linux", "local-windows", "local-linux"])
        files = sign.limits(VERSION)
        self.assertEqual(len(files), 14)
        self.assertEqual({n for n in files if n.endswith(".json")},
                         {"SOURCE.json", "windows-x86_64.json", "linux-x86_64.json"})
        for suffix in ("linux-x86_64.tar.gz", "windows-x86_64.zip"):
            name = f"ThousandPonds-Local_{VERSION}_{suffix}"
            self.assertEqual(files[name], 192 * 1024 * 1024)
            self.assertEqual(files[name + ".sig"], 4096)

    def test_entry_point_fails_without_secrets(self):
        with patch.dict(os.environ, release.tool_env(), clear=True):
            self.receipts()
            cmd = [sys.executable, "-IB", sign.__file__, "sign", "--version", VERSION,
                   "--source", self.source, "--input", self.inputs, "--output", self.output,
                   "--tool", self.root / "absent"]
            denied = subprocess.run(cmd, capture_output=True, timeout=30)
            self.assertNotEqual(denied.returncode, 0)
            self.assertFalse(self.output.exists())

    @unittest.skipUnless(TOOL, "Pass --tool to test the two clean CLI steps")
    def test_minimal_checkout_and_fresh_process_verification(self):
        # In an unconnected temporary checkout only, bind two disposable public
        # keys. Use the same files as the sparse checkout, without node_modules.
        sign.tool.verified_cli(TOOL)
        src = self.root / "source"
        for name in ("scripts/preview_common.py", "scripts/preview_sign.py", "scripts/prepare_release.py",
                     "scripts/preview_tool.py", "desktop/package-lock.json", "release-notes/" + VERSION + ".md"):
            dest = src / name
            dest.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(c.ROOT / name, dest)
        script = src / "scripts/preview_common.py"
        text = script.read_text("utf-8")
        pubs = {}
        for channel in ("stable", "preview"):
            pub, secret = temporary_key(self.root, channel)
            pubs[channel] = pub
            raw = release.public_key(pub)
            kid, fingerprint = c.PINS[channel]
            text = text.replace(kid, raw[2:10][::-1].hex().upper())
            text = text.replace(fingerprint, hashlib.sha256(raw[10:]).hexdigest())
        script.write_text(text, encoding="utf-8")
        (script.parent / "preview_keys.json").write_bytes(release.encode(pubs))
        second = "0.1.1-preview.2"
        (src / "release-notes" / (second + ".md")).write_text(
            f"# 千潭阁 {second}\n\n- 验证升级后预览渠道和助手记录仍然保留。\n", encoding="utf-8")
        env = release.tool_env()
        for args in (["init", "-q"], ["add", "."], ["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                                                  "commit", "-qm", "Disposable signer fixture"]):
            subprocess.run(["git", *args], cwd=src, env=env, capture_output=True, check=True)
        sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=src, env=env).decode().strip()
        spec = importlib.util.spec_from_file_location("fixture_common", script)
        policy = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(policy)
        env.update(GITHUB_ACTIONS="true", GITHUB_EVENT_NAME="workflow_dispatch",
                   GITHUB_REPOSITORY_ID="1500988729", GITHUB_REF="refs/heads/main",
                   GITHUB_RUN_ATTEMPT="1", GITHUB_SHA=sha, PREVIEW_APPROVED="true")
        creds = {release.KEY: secret, release.PASSWORD: "local-fixture-only"}
        for version in (VERSION, second):
            for target in policy.PACKAGES:
                package = self.inputs / target / (target + ".bin")
                with package.open("ab") as f:
                    f.write(version.encode())
                receipt = policy.receipt(package, target, version, sha)
                env[target.upper().replace("-", "_") + "_RECEIPT"] = release.encode(receipt).decode()
            for op, extra, expected in [
                    ("sign", {**creds, "GITHUB_REF": "refs/heads/other"}, 1),
                    ("sign", creds, 0), ("verify", creds, 1), ("verify", {}, 0)]:
                cmd = [sys.executable, "-IB", "scripts/preview_sign.py", op, "--input", self.inputs,
                       "--output", self.root / version, "--version", version, "--tool", TOOL, "--source", sha]
                result = subprocess.run(cmd, cwd=src, env={**env, **extra}, capture_output=True, timeout=60)
                for sensitive in creds.values():
                    self.assertFalse(sensitive.encode() in result.stdout + result.stderr)
                self.assertEqual(result.returncode, expected, op)
        first = c.strict_json((self.root / VERSION / "SOURCE.json").read_bytes())
        last = c.strict_json((self.root / second / "SOURCE.json").read_bytes())
        for target in c.PACKAGES:
            self.assertEqual(first[target]["keys_sha256"], last[target]["keys_sha256"])
            self.assertNotEqual(first[target]["notes_sha256"], last[target]["notes_sha256"])
            self.assertNotEqual(first[target]["sha256"], last[target]["sha256"])

    @unittest.skipUnless(TOOL, "Pass --tool to exercise the real pinned signer")
    def test_temporary_keys_end_to_end(self):
        sign.tool.verified_cli(TOOL)
        with patch.dict(os.environ, release.tool_env(), clear=True):
            pub, secret = temporary_key(self.root, "preview")
            other_pub, wrong_secret = temporary_key(self.root, "other")
            # Test-only substitution, no command-line or production override.
            with patch.object(c, "keys", return_value={"stable": other_pub, "preview": pub}):
                receipts = self.receipts()
                args = (self.inputs, self.output, VERSION, self.source, receipts, TOOL)
                for key, password in ((wrong_secret, "local-fixture-only"), (secret, "wrong")):
                    with patch.dict(os.environ, {release.KEY: key, release.PASSWORD: password}):
                        with self.assertRaises(ValueError):
                            sign.stage(*args)
                    self.assertFalse(self.output.exists())
                with patch.dict(os.environ, {release.KEY: secret, release.PASSWORD: "local-fixture-only"}):
                    sign.stage(*args)
                self.assertNotIn(release.KEY, os.environ)
                verify = lambda: sign.verify(self.output, VERSION, self.source, receipts)
                verify()
                self.assertEqual(len(list(self.output.iterdir())), 14)
                client = sign.load("preview_verify_local")
                with patch.object(client.common, "keys", return_value=c.keys()):
                    for platform in c.PLATFORMS:
                        self.assertEqual(client.verify(self.output, platform, VERSION), self.source)
                    local = self.output / c.local_name("local-linux", VERSION)
                    old = local.read_bytes()
                    try:
                        local.write_bytes(old + b"changed")
                        with self.assertRaises(ValueError):
                            client.verify(self.output, "linux", VERSION)
                    finally:
                        local.write_bytes(old)
                for p in self.output.iterdir():
                    data = p.read_bytes()
                    self.assertNotIn(secret.encode(), data)
                    self.assertNotIn(b"local-fixture-only", data)
                    try:
                        p.write_bytes(data[:len(data)//2])
                        with self.subTest(asset=p.suffix), self.assertRaises(ValueError):
                            verify()
                    finally:
                        p.write_bytes(data)
                (self.output / "unexpected").touch()
                with self.assertRaises(ValueError):
                    verify()


if __name__ == "__main__":
    if any(k.startswith("TAURI_SIGNING_") for k in os.environ):
        raise SystemExit("Signing credentials are forbidden in tests")
    unittest.main()
