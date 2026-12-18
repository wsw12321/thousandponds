"""Offline native preview build tests. No compiler, package manager, network or signing keys."""
from contextlib import redirect_stdout
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("preview_build", Path(__file__).resolve().with_name("preview_build.py"))
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)
common = build.common
release = build.release
SOURCE = "ab" * 20
VERSION = "0.1.1-preview.1"


def elf(appimage):
    header = bytearray(128)
    header[:7] = b"\x7fELF\x02\x01\x01"
    if appimage:
        header[8:11] = b"AI\x02"
    struct.pack_into("<HH", header, 16, 3, 62)
    struct.pack_into("<Q", header, 40, 64)
    struct.pack_into("<HH", header, 58, 64, 1)
    return bytes(header)


class Asset(io.BytesIO):
    status = 200

    def geturl(self):
        return "https://release-assets.githubusercontent.com/example"


class PreviewBuild(unittest.TestCase):
    def setUp(self):
        self.work = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.output = self.work / "built"
        self.receipts = self.work / "receipt"
        self.cache = self.work / "cache"
        self.env = {
            "CARGO_TARGET_DIR": str(self.work / "target"), "XDG_CACHE_HOME": str(self.cache),
            "GITHUB_OUTPUT": str(self.receipts), "GITHUB_ACTIONS": "true", "GITHUB_TOKEN": "test",
            "NODE_OPTIONS": "test", "ProgramFiles": str(self.work),
        }
        (self.work / "7-Zip").mkdir()
        (self.work / "7-Zip/7z.exe").touch()
        self.enterContext(patch.object(build.os, "environ", self.env))
        self.enterContext(patch.object(build.platform, "machine", return_value="AMD64"))
        self.enterContext(patch.object(release, "node", return_value="node"))
        self.enterContext(patch.object(release, "NOTES", self.work))
        for version in (VERSION, "0.1.1-preview.2"):
            (self.work / (version + ".md")).write_text(f"# 千潭阁 {version}\n\n示例更新\n", encoding="utf8")
        self.host = self.enterContext(patch.object(sys, "platform", "linux"))
        self.target = "linux"
        self.version = VERSION
        self.triple = "x86_64-unknown-linux-gnu"
        self.package = elf(True) + b"hsqs"
        self.child = self.enterContext(patch.object(build.subprocess, "run", side_effect=self.compile))
        self.enterContext(patch.object(build.subprocess, "check_output", side_effect=self.output_of))
        self.enterContext(patch.object(release, "read_member", side_effect=self.desktop))
        self.resources = self.enterContext(patch.object(release, "verify_resources"))
        tool = ("tool", "https://github.com/fixture", 3, hashlib.sha256(b"abc").hexdigest())
        self.enterContext(patch.object(build, "LINUX_TOOLS", (tool,)))
        self.fetch = self.enterContext(patch.object(build, "urlopen", return_value=Asset(b"abc")))
        self.enterContext(patch.object(build.shutil, "which", return_value=str(self.work / "unsquashfs")))

    def output_of(self, command, **kwargs):
        if command == ["rustc", "-vV"]:
            return f"host: {self.triple}\n".encode()
        if command[:2] == ["git", "rev-parse"]:
            return SOURCE.encode()
        if command[:2] == ["git", "status"]:
            return b""
        self.fail("Unexpected child process")

    def compile(self, cmd, cwd, env, check):
        self.assertTrue(check)
        self.assertEqual(cwd, build.DESKTOP)
        self.assertFalse({"GITHUB_OUTPUT", "GITHUB_TOKEN", "NODE_OPTIONS"} & env.keys())
        if cmd[0] in ("npm", "npm.cmd"):
            self.assertEqual(cmd[1:], ["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
            self.assertFalse(any(k.startswith("THOUSANDPONDS_") for k in env))
            return
        _, bundle, suffix, _ = common.PLATFORMS[self.target]
        self.assertEqual(cmd[:5], ["node", release.CLI, "build", "--ci", "--config"])
        self.assertEqual(json.loads(cmd[5].read_bytes()), {"version": self.version})
        self.assertEqual(cmd[6:], ["--bundles", bundle, "--", "--locked"])
        for channel, key in common.keys().items():
            self.assertEqual(env[f"THOUSANDPONDS_{channel.upper()}_PUBKEY"], key)
        directory = Path(env["CARGO_TARGET_DIR"]) / "release/bundle" / bundle
        directory.mkdir(parents=True)
        (directory / f"千潭阁_{self.version}{suffix}").write_bytes(self.package)

    def desktop(self, command, limit, *, digest=None):
        if digest:
            prefix = "codex-agent\\" if self.target == "windows" else "usr/lib/千潭阁/codex-agent/"
            binary = (prefix + "codex.exe" if self.target == "windows"
                      else "usr/libexec/thousandponds/codex-agent/codex")
            self.assertIn(command[-1], [binary, prefix + "LICENSE", prefix + "NOTICE", prefix + "RATATUI-LICENSE"])
            self.assertRegex(digest, "^[0-9a-f]{64}$")
            return
        self.assertIn(command[-1], ("thousandponds.exe", "usr/bin/thousandponds"))
        if self.target == "windows":
            header = b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0d\x86"
        else:
            header = (elf(False) + b"__TAURI_BUNDLE_TYPE_VAR_APP" +
                      f"ThousandPonds-AppImage-v1:{self.version}\0".encode())
        return b"\0".join([header, release.APP_ID.encode(), b"ThousandPonds-Updater",
                           *(value.encode() for value in common.keys().values())])

    def invoke(self, command):
        argv = ["preview_build.py", command, "--version", self.version, "--source", SOURCE,
                "--platform", self.target, "--output" if command == "build" else "--input", str(self.output)]
        with patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()):
            build.main()
        label, data = self.receipts.read_text().splitlines()[-1].split("=", 1)
        self.assertEqual(label, "receipt")
        return json.loads(data)

    def test_linux_cli_build_then_inspect(self):
        receipt = self.invoke("build")
        self.assertEqual(receipt["sha256"], hashlib.sha256(self.package).hexdigest())
        self.assertEqual(build.single_input(self.output, "linux").read_bytes(), self.package)
        self.assertEqual((self.cache / "tauri/tool").read_bytes(), b"abc")
        self.assertEqual(self.invoke("inspect"), receipt)
        self.assertEqual(self.child.call_count, 2)
        self.assertEqual(self.fetch.call_count, 1)
        self.assertEqual(len(self.receipts.read_text().splitlines()), 2)

    def test_windows_cli_next_preview_checks_inner_resources_in_private_folder(self):
        sys.platform, self.target = "win32", "windows"
        self.triple = "x86_64-pc-windows-msvc"
        self.version = "0.1.1-preview.2"
        self.package = b"MZ synthetic NSIS"
        receipt = self.invoke("build")
        self.assertEqual(receipt["version"], self.version)
        self.assertEqual(self.invoke("inspect"), receipt)
        self.assertEqual(self.resources.call_count, 4)
        self.assertFalse((self.work / "desktop.exe").exists())
        self.fetch.assert_not_called()

    def test_untrusted_configuration_and_mismatched_toolchain_fail_before_build(self):
        for name in ("TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
                     "THOUSANDPONDS_FIXTURE_PREVIEW_PUBKEY", "THOUSANDPONDS_STABLE_PUBKEY", "TAURI_CONFIG"):
            with self.subTest(name=name), patch.dict(self.env, {name: "dummy"}), self.assertRaises(release.Invalid):
                build.check_host("linux")
        with self.assertRaises(release.Invalid):
            build.check_host("windows")
        with self.assertRaises(release.Invalid):
            common.metadata(VERSION, "00" * 20)
        self.triple = "x86_64-pc-windows-gnu"
        with self.assertRaises(release.Invalid):
            build.compile_package("linux", VERSION, self.work)
        self.child.assert_not_called()
        self.fetch.assert_not_called()

    def test_changed_or_unavailable_tool_stops_before_execution(self):
        for i, response in enumerate((Asset(b"abcx"), Asset(b"abd"), OSError("network"))):
            self.fetch.side_effect = [response]
            cache = self.work / str(i)
            with self.assertRaisesRegex(release.Invalid, "tool"):
                build.prepare_tools(cache)
            self.assertFalse((cache / "tauri/tool").exists())

    def test_inspection_rejects_extra_entries_links_wrong_header_and_unkeyed_program(self):
        self.output.mkdir()
        package = self.output / "linux.bin"
        package.write_bytes(self.package)
        extra = self.output / "hidden"
        extra.hardlink_to(package)
        with self.assertRaises(release.Invalid):
            build.single_input(self.output, "linux")
        with self.assertRaises(release.Invalid):
            common.receipt(package, "linux", VERSION, SOURCE)
        extra.unlink()
        with patch.object(release, "read_member", return_value=elf(False)), self.assertRaises(release.Invalid):
            build.validate(package, "linux", VERSION, SOURCE, self.work)
        package.write_bytes(b"MZ")
        with self.assertRaises(release.Invalid):
            build.validate(package, "linux", VERSION, SOURCE, self.work)
        self.assertFalse(self.receipts.exists())


if __name__ == "__main__":
    unittest.main()
