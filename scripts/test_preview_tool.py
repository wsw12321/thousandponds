"""Offline tests for the preview signer's download, lock and isolated installation."""
import base64
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("tool", Path(__file__).with_name("preview_tool.py"))
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)
FAKE = b"deterministic test data, never loaded as code"


def archive(*types):
    out = io.BytesIO()
    with tarfile.open(mode="w:gz", fileobj=out) as tar:
        for kind in types:
            info = tarfile.TarInfo(tool.MEMBER)
            info.type = kind
            if info.isfile():
                info.size = len(FAKE)
            else:
                info.linkname = "outside"
            tar.addfile(info, io.BytesIO(FAKE))
    return out.getvalue()


def simulated_pins(data):
    sha512 = base64.b64encode(hashlib.sha512(data).digest()).decode("ascii")
    return patch.multiple(tool, ARCHIVE_SIZE=len(data), INTEGRITY="sha512-" + sha512,
                          BINARY_SIZE=len(FAKE), BINARY_SHA256=hashlib.sha256(FAKE).hexdigest())


class SignerTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.directory = self.root / "vendor"
        self.enterContext(patch.object(tool.os, "environ", {}))
        self.enterContext(patch.object(tool.urllib.request, "build_opener",
                                       side_effect=AssertionError("Network request")))

    def test_authenticate_before_parsing_and_reject_redirects(self):
        with patch.object(tarfile, "open", side_effect=AssertionError("Parsed untrusted archive")):
            with self.assertRaises(ValueError):
                tool._binary(b"unexpected")
        with self.assertRaises(ValueError):
            tool._NoRedirect().redirect_request(None, None, 302, "", {}, tool.URL)

    def test_exactly_one_regular_member_and_independent_native_digest(self):
        good = archive(tarfile.REGTYPE)
        with simulated_pins(good):
            self.assertEqual(tool._binary(good), FAKE)
            with patch.object(tool, "BINARY_SHA256", "0" * 64), self.assertRaises(ValueError):
                tool._binary(good)
        for kinds in ((), (tarfile.REGTYPE, tarfile.REGTYPE), (tarfile.SYMTYPE,), (tarfile.LNKTYPE,)):
            data = archive(*kinds)
            with self.subTest(kinds=kinds), simulated_pins(data), self.assertRaises(ValueError):
                tool._binary(data)

    def test_lock_matches_reviewed_dependency(self):
        tool._check_lock()
        lock = json.loads(tool.LOCK.read_bytes())
        tmp = self.root / "lock.json"
        key = "node_modules/" + tool.PACKAGE
        for field in ("integrity", "resolved", "version", "os", "cpu", "libc"):
            with self.subTest(field=field), patch.dict(lock["packages"][key], {field: "changed"}):
                tmp.write_text(json.dumps(lock), encoding="utf-8")
                with patch.object(tool, "LOCK", tmp), self.assertRaises(ValueError):
                    tool._check_lock()

    def test_install_never_uses_credentials_or_existing_directories(self):
        for name in ("TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
                     "TAURI_SIGNING_PRIVATE_KEY_PATH"):
            with patch.dict(tool.os.environ, {name: ""}), self.assertRaises(ValueError):
                tool.install(self.directory)
        self.directory.mkdir()
        with self.assertRaises(ValueError):
            tool.install(self.directory)
        self.assertFalse(list(self.directory.iterdir()))

    def test_verified_cli_rechecks_all_files_and_dependency_lock_offline(self):
        with patch.multiple(tool, BINARY_SIZE=len(FAKE), BINARY_SHA256=hashlib.sha256(FAKE).hexdigest()):
            with patch.object(tool, "_download", return_value=b"stub"), \
                    patch.object(tool, "_binary", return_value=FAKE):
                tool.install(self.directory)
            cli = tool.verified_cli(self.directory)
            self.assertEqual(cli, self.directory / "cli.cjs")
            with patch.object(tool, "LOCK", self.root / "missing"), self.assertRaises(ValueError):
                tool.verified_cli(self.directory)
            for path in (cli, self.directory / "tauri.node"):
                original = path.read_bytes()
                path.chmod(0o600)
                path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
                with self.assertRaises(ValueError):
                    tool.verified_cli(self.directory)
                path.write_bytes(original)
            (self.directory / "extra").touch()
            with self.assertRaises(ValueError):
                tool.verified_cli(self.directory)

    def test_refuse_symlink_hardlink_and_shared_directory(self):
        self.directory.mkdir(mode=0o700)
        cli = self.directory / "cli.cjs"
        binary = self.directory / "tauri.node"
        outside = self.root / "external"
        cli.write_bytes(tool.WRAPPER)
        outside.write_bytes(FAKE)
        with patch.multiple(tool, BINARY_SIZE=len(FAKE), BINARY_SHA256=hashlib.sha256(FAKE).hexdigest()):
            for link in (binary.symlink_to, binary.hardlink_to):
                link(outside)
                with self.assertRaises(ValueError):
                    tool.verified_cli(self.directory)
                binary.unlink()
            binary.write_bytes(FAKE)
            self.assertEqual(tool.verified_cli(self.directory), cli)
            self.directory.chmod(0o755)
            with self.assertRaises(ValueError):
                tool.verified_cli(self.directory)


if __name__ == "__main__":
    unittest.main()
