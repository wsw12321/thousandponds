"""Offline preflight tests. Pass --exercise-signer locally to generate disposable Tauri keys."""
import base64
import hashlib
import importlib.util
import json
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("release", Path(__file__).with_name("prepare_release.py"))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
VERSION = "0.1.1-preview.1"
EXERCISE = "--exercise-signer" in sys.argv
if EXERCISE:
    sys.argv.remove("--exercise-signer")


class Preflight(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.source = self.tmp / "notes.md"

    def test_supported_versions_and_newlines(self):
        self.assertIn("预览", release.read_notes(VERSION, "preview"))
        for version, channel in (("0.0.0", "stable"), ("65535.65535.65535", "stable"),
                                 ("0.0.1-preview.65535", "preview")):
            text = f"# 千潭阁 {version}\n\n- 修复了窗口显示问题。\n"
            self.source.write_bytes(text.replace("\n", "\r\n").encode())
            self.assertEqual(release.read_notes(version, channel, self.source), text)

    def test_bad_channel_semver_or_range(self):
        for version, channel in (
            ("0.1.1", "preview"), (VERSION, "stable"), ("0.1.1", "latest"),
            ("01.2.3", "stable"), ("0.1.1-preview.01", "preview"),
            ("0.1.1-preview.0", "preview"), ("0.1.1-preview.65536", "preview"),
            ("65536.0.0", "stable"), ("1.0.0+foo", "stable"), ("1.0.0-rc.1", "preview"),
            ("1.0.0-preview.1.0", "preview"), ("1.0.٠", "stable"), ("../1.0.0", "stable"),
        ):
            self.source.write_text(f"# 千潭阁 {version}\n\n- 修订说明", encoding="utf-8")
            with self.subTest(version=version), self.assertRaises(release.Invalid):
                release.read_notes(version, channel, self.source)

    def test_notes_are_versioned_plain_text_and_complete(self):
        header = f"# 千潭阁 {VERSION}\n".encode()
        for body in (" ", "## 更新内容\n- ", "TBD", "请替换", "x\u202ey", "x\x00y", "x\t", "<b>text",
                     "[link](data:test)", "字" * 5462, "TODO"):
            self.source.write_bytes(header + body.encode())
            with self.subTest(body=body[:10]), self.assertRaises(release.Invalid):
                release.read_notes(VERSION, "preview", self.source)
        self.source.write_bytes(header + b"z" * (release.MAX_NOTES - len(header)))
        self.assertEqual(len(release.read_notes(VERSION, "preview", self.source).encode()),
                         release.MAX_NOTES)
        for data in (b"", header + b"\xff", b"# wrong\nReal body"):
            self.source.write_bytes(data)
            with self.assertRaises(ValueError):
                release.read_notes(VERSION, "preview", self.source)
        for channel in release.CHANNELS:
            template = release.NOTES / f"{channel}.template.md"
            text = template.read_text(encoding="utf-8")
            self.source.write_text(header.decode() + text.partition("\n")[2], encoding="utf-8")
            with self.assertRaises(release.Invalid):
                release.read_notes(VERSION, "preview", self.source)

    def test_notes_only_subcommand_never_needs_tools_or_credentials(self):
        command = [sys.executable, "-IB", release.__file__, "--channel", "preview", "--version", VERSION]
        env = release.tool_env()
        env["PATH"] = ""
        for args, success in [(["--check-notes"], True), ([], False),
                              (["--output", self.tmp, "--check-notes"], False)]:
            result = subprocess.run(command + args, capture_output=True, env=env)
            self.assertEqual(result.returncode == 0, success)

    def test_unsupported_platform_or_wrong_asset_cannot_reach_signing(self):
        candidate = self.tmp / f"千潭阁_{VERSION}_x64-setup.exe"
        candidate.write_bytes(b"MZ")
        with patch.object(release, "sys", SimpleNamespace(platform="linux")), self.assertRaises(release.Invalid):
            release.prepare(candidate, self.tmp / "out", VERSION, "preview", "notes")
        with patch.object(release, "sys", SimpleNamespace(platform="win32")):
            for source, destination in [(self.tmp / "renamed.exe", self.tmp / "out"),
                                        (candidate, self.tmp)]:
                with self.assertRaises(release.Invalid):
                    release.prepare(source, destination, VERSION, "preview", "notes")
        with self.assertRaises(release.Invalid):
            release.read_file(candidate, 1)
        candidate.write_bytes(b"not a Windows executable")
        with self.assertRaises(release.Invalid):
            release.check_installer(candidate, VERSION, {})

    def test_packaged_app_identity_architecture_and_keys(self):
        keys = {"stable": "first_public", "preview": "second_public"}
        app = (b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0d\x86"
               + release.APP_ID.encode() + b"first_public second_public ThousandPonds-Updater")
        release.check_program(app, keys)
        fixture = app.replace(b"ThousandPonds-Updater", b"update-fixture")
        release.check_program(fixture, keys, local_fixture=True)
        for rejected in (fixture, app + b"update-fixture", app.replace(b"ThousandPonds-Updater", b"")):
            with self.assertRaises(release.Invalid):
                release.check_program(rejected, keys)
        for marker in (b"MZ", b"d\x86", b"thousandponds", b"second_public", b"first_public"):
            with self.assertRaises(release.Invalid):
                release.check_program(app.replace(marker, b"_"), keys)

    def test_missing_secrets_and_malformed_channel_keys_are_rejected(self):
        with patch.object(release.os, "environ", {}):
            with self.assertRaises(release.Invalid):
                release.configured_keys()
            with self.assertRaises(release.Invalid):
                release.sign(self.tmp / "never", VERSION, "")
        for bad in ("not-base64", release.b64(b"not a public key")):
            with self.assertRaises(ValueError):
                release.public_key(bad)


@unittest.skipUnless(EXERCISE, "explicit --exercise-signer required")
class TemporarySigning(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        directory = tempfile.TemporaryDirectory()
        cls.addClassCleanup(directory.cleanup)
        cls.root = Path(directory.name)
        cls.env = release.tool_env()
        password = secrets.token_hex(24)
        for channel in release.CHANNELS:
            key = cls.root / channel
            result = subprocess.run([release.node(), release.CLI, "signer", "generate", "--ci",
                                     "-p", password, "-w", key], env=release.tool_env(),
                                    capture_output=True, timeout=120)
            if result.returncode:
                raise RuntimeError("Cannot create disposable key")
            cls.env[f"THOUSANDPONDS_{channel.upper()}_PUBKEY"] = key.with_suffix(".pub").read_text().strip()
        cls.env[release.KEY] = (cls.root / "preview").read_text().strip()
        cls.env[release.PASSWORD] = password

    def test_signed_envelope_installer_and_rejections(self):
        with patch.object(release.os, "environ", self.env):
            keys = release.configured_keys()
            folder = self.root / "signed"
            folder.mkdir()
            target = folder / f"ThousandPonds_{VERSION}_x64-setup.exe"
            target.write_bytes(b"MZ synthetic bytes for detached signature tests only")
            notes = release.read_notes(VERSION, "preview")
            release.build_files(folder, target, VERSION, "preview", notes, keys["preview"])
            envelope = json.loads((folder / "windows-x86_64.json").read_bytes())
            self.assertEqual(set(envelope), {"manifest", "signature"})
            raw = base64.b64decode(envelope["manifest"], validate=True)
            self.assertEqual(raw, (self.root / "payload.json").read_bytes())
            payload = json.loads(raw)
            self.assertEqual(set(payload), {"version", "channel", "notes", "platforms"})
            self.assertEqual((payload["version"], payload["channel"]), (VERSION, "preview"))
            self.assertEqual(payload["notes"].encode(), (folder / "RELEASE_NOTES.md").read_bytes())
            self.assertEqual(set(payload["platforms"]), {"windows-x86_64-nsis"})
            asset = payload["platforms"]["windows-x86_64-nsis"]
            sig = Path(str(target) + ".sig").read_text().strip()
            self.assertEqual(asset, {
                "url": f"https://github.com/wsw12321/thousandponds/releases/download/v{VERSION}/{target.name}",
                "size": len(target.read_bytes()), "sha256": hashlib.sha256(target.read_bytes()).hexdigest(),
                "signature": sig,
            })
            for path, signature in ((self.root / "payload.json", envelope["signature"]), (target, sig)):
                release.verify_signature(path, VERSION, keys["preview"], signature)
                with self.assertRaises(release.Invalid):
                    release.verify_signature(path, VERSION, keys["stable"], signature)
                with self.assertRaises(release.Invalid):
                    release.verify_signature(path, "0.1.1-preview.2", keys["preview"], signature)
                path.write_bytes(path.read_bytes() + b"!")
                with self.assertRaises(release.Invalid):
                    release.verify_signature(path, VERSION, keys["preview"], signature)

    def test_wrong_private_key_password_or_duplicate_public_key(self):
        keys = self.env.copy()
        keys["THOUSANDPONDS_STABLE_PUBKEY"] = keys["THOUSANDPONDS_PREVIEW_PUBKEY"]
        with patch.object(release.os, "environ", keys), self.assertRaises(release.Invalid):
            release.configured_keys()
        name = self.root / "test.bin"
        name.write_bytes(b"fixture")
        for password in ["", "incorrect", self.env[release.PASSWORD]]:
            env = {**self.env, release.PASSWORD: password}
            with patch.object(release.os, "environ", env), self.assertRaises(release.Invalid):
                release.sign(name, VERSION, self.env["THOUSANDPONDS_STABLE_PUBKEY"])

    def test_staging_is_all_or_nothing_and_never_overwrites(self):
        # Native PE and NSIS checks are exercised separately by the Windows smoke.
        version = "1.0.0"
        installer = self.root / f"千潭阁_{version}_x64-setup.exe"
        installer.write_bytes(b"MZ synthetic staging test")
        out = self.root / "release"
        env = self.env.copy()
        with (patch.object(release, "sys", SimpleNamespace(platform="win32")),
              patch.object(release.os, "environ", env),
              patch.object(release, "check_installer")):
            args = (installer, out, version, "stable", "# 千潭阁 1.0.0\n\n测试更新。\n")
            with self.assertRaises(release.Invalid):
                release.prepare(*args)  # Wrong channel key
            self.assertFalse(out.exists())
            env[release.KEY] = (self.root / "stable").read_text().strip()
            release.prepare(*args)
            self.assertEqual({p.name for p in out.iterdir()}, {
                "ThousandPonds_1.0.0_x64-setup.exe", "ThousandPonds_1.0.0_x64-setup.exe.sig",
                "windows-x86_64.json", "RELEASE_NOTES.md",
            })
            with self.assertRaises(release.Invalid):
                release.prepare(*args)


if __name__ == "__main__":
    unittest.main()
