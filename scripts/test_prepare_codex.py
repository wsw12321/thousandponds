"""Offline Codex staging tests. Only synthetic archives are opened or written."""
import base64
import hashlib
import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("agent", Path(__file__).with_name("prepare_codex.py"))
agent = importlib.util.module_from_spec(spec)
spec.loader.exec_module(agent)


class CodexPackaging(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.dest = self.work / "codex-agent"
        self.dest.mkdir()
        self.archive = self.work / "fixture.tgz"
        self.data = b"synthetic file"
        for name, digest in agent.PINS["notices"].items():
            agent.verify(agent.DEST / name, digest)
            (self.dest / name).write_bytes((agent.DEST / name).read_bytes())
        self.fetch = self.enterContext(patch.object(agent, "download", side_effect=AssertionError("network")))

    def fixture(self, platform="linux-x64", kind=tarfile.REGTYPE):
        pin = agent.PINS["platforms"][platform]
        name = "codex.exe" if platform == "win32-x64" else "codex"
        binary = self.dest / name
        with tarfile.open(self.archive, "w:gz") as package:
            for path in ("../../untrusted", f"package/vendor/{pin['vendor']}/bin/{name}"):
                member = tarfile.TarInfo(path)
                member.size = len(self.data)
                member.type = kind
                package.addfile(member, io.BytesIO(self.data))
        self.enterContext(patch.dict(pin, {
            "sha512": base64.b64encode(hashlib.sha512(self.archive.read_bytes()).digest()).decode(),
            "archiveSize": self.archive.stat().st_size,
            "sha256": hashlib.sha256(self.data).hexdigest(), "size": len(self.data),
        }))
        return binary

    def test_native_manifests_and_staged_cache(self):
        self.assertEqual(set(agent.TARGETS.values()), agent.PINS["platforms"].keys())
        for name, pin in agent.PINS["platforms"].items():
            with self.subTest(platform=name):
                self.assertEqual(len(base64.b64decode(pin["sha512"], validate=True)), 64)
                self.assertEqual(len(bytes.fromhex(pin["sha256"])), 32)
                binary = self.fixture(name)
                self.assertEqual(agent.prepare(self.dest, name, archive=self.archive), binary)
                self.assertEqual(binary.read_bytes(), self.data)
                self.assertFalse((self.work / "untrusted").exists())
                self.assertEqual(agent.prepare(self.dest, name), binary)
                self.assertEqual(agent.prepare(self.dest, name, check=True), binary)
                binary.unlink()

    def test_reject_stale_tampered_and_unexpected_files(self):
        binary = self.fixture()
        with self.assertRaises(ValueError):
            agent.prepare(self.dest, "linux-x64", check=True)
        binary.write_bytes(b"x" * len(self.data))
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            agent.prepare(self.dest, "linux-x64")
        (self.dest / "other").touch()
        with self.assertRaisesRegex(ValueError, "unexpected file"):
            agent.prepare(self.dest, "linux-x64", archive=self.archive)
        (self.dest / "other").unlink()
        (self.dest / "NOTICE").write_bytes(b"bad notice")
        with self.assertRaisesRegex(ValueError, "NOTICE"):
            agent.prepare(self.dest, "linux-x64", archive=self.archive)

    def test_wrong_archive_or_binary_cannot_replace_an_existing_file(self):
        binary = self.fixture()
        binary.write_bytes(b"existing")
        pin = agent.PINS["platforms"]["linux-x64"]
        for field, value in (("archiveSize", 10), ("sha512", "AA=="), ("sha256", "a" * 64), ("size", 1)):
            with self.subTest(field=field), patch.dict(pin, {field: value}), self.assertRaises(ValueError):
                agent.prepare(self.dest, "linux-x64", archive=self.archive)
            self.assertEqual(binary.read_bytes(), b"existing")
        self.fixture(kind=tarfile.SYMTYPE)
        with self.assertRaisesRegex(ValueError, "layout"):
            agent.prepare(self.dest, "linux-x64", archive=self.archive)
        self.assertEqual(binary.read_bytes(), b"existing")

    def test_unsupported_targets_fail_before_download(self):
        with patch.dict(agent.os.environ, {"TAURI_ENV_TARGET_TRIPLE": "universal-apple-darwin"}):
            with self.assertRaises(ValueError):
                agent.target()


if __name__ == "__main__":
    unittest.main()
