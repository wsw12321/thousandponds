"""Offline tests. No Apple command, installed CLI or application is run."""
import contextlib
import hashlib
import importlib.util
import io
from pathlib import Path
import plistlib
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location("preflight", Path(__file__).with_name("macos_preflight.py"))
pre = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pre)


class PreflightTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.output = io.StringIO()
        self.stdout = contextlib.redirect_stdout(self.output)
        self.stdout.__enter__()
        self.addCleanup(self.stdout.__exit__, None, None, None)

    def test_both_architectures_match_reviewed_platform_table(self):
        table = (pre.ROOT / "docs/v1/平台验证.md").read_text(encoding="utf-8")
        seen = set()
        for name in pre.TOOLS:
            for arch in pre.ARCH:
                version, (_, team), digest = pre.release_rule(name, arch)
                row, = (line for line in table.splitlines() if digest in line)
                self.assertIn(version, row)
                self.assertIn("arm64" if arch == "arm64" else "x64", row)
                self.assertIn(team, table)
                seen.add(digest)
        self.assertEqual(len(seen), 6)

    def test_version_text_and_unsafe_permissions_do_not_authorize(self):
        path = self.base / "codex"
        path.write_bytes(b"codex 0.178.0")
        path.chmod(0o700)
        run = Mock()
        with patch.object(pre, "candidates", return_value=[path]):
            with self.assertRaises(ValueError):
                pre.check_cli(run, "codex", "arm64", pre.release_rule("codex", "arm64"))
            run.assert_not_called()
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            self.assertTrue(pre.matches(path, digest))
            path.chmod(0o702)
            self.assertFalse(pre.matches(path, digest))

    def test_cli_verifies_signature_only_and_fails_closed(self):
        f = self.base / "test binary"
        f.write_bytes(b"synthetic")
        f.chmod(0o700)
        run = Mock()
        rule = ("test", ("codex", "2DC432GLL2"), hashlib.sha256(f.read_bytes()).hexdigest())
        with patch.object(pre, "candidates", return_value=[f]):
            pre.check_cli(run, "codex", "arm64", rule)
            args = run.call_args.args
            self.assertEqual(args[:4], ("/usr/bin/codesign", "--verify", "--strict", "-R"))
            self.assertIn("2DC432GLL2", args[4])
            run.side_effect = subprocess.CalledProcessError(1, "codesign")
            with self.assertRaises(ValueError):
                pre.check_cli(run, "codex", "arm64", rule)

    def test_existing_app_structure_architecture_and_signing_requirement(self):
        app = self.base / "千潭阁 test.app"
        exe = app / "Contents/MacOS/thousandponds"
        exe.parent.mkdir(parents=True)
        exe.touch(mode=0o700)
        cfg = pre.json.loads(pre.APP_CONFIG.read_text(encoding="utf-8"))
        info = dict(CFBundleIdentifier=cfg["identifier"], CFBundleExecutable=exe.name,
                    CFBundlePackageType="APPL", CFBundleShortVersionString=cfg["version"])
        plist = app / "Contents/Info.plist"
        plist.write_bytes(plistlib.dumps(info, fmt=plistlib.FMT_BINARY))
        run = Mock(return_value="arm64")
        pre.check_app(run, app, "arm64", "TESTTEAM01")
        self.assertIn("--deep", run.call_args.args)
        self.assertIn("TESTTEAM01", run.call_args.args[-2])
        with self.assertRaises(ValueError):
            pre.check_app(run, app, "x86_64", "TESTTEAM01")
        info["CFBundleIdentifier"] = "different.app"
        plist.write_bytes(plistlib.dumps(info))
        with self.assertRaises(ValueError):
            pre.check_app(run, app, "arm64", "TESTTEAM01")

    def test_other_hosts_and_rosetta_never_launch_cli(self):
        with patch.object(pre.sys, "argv", ["preflight"]), patch.object(pre.platform, "machine", return_value="x86_64"), \
             patch.object(pre.subprocess, "run") as run:
            with patch.object(pre.sys, "platform", "linux"):
                self.assertEqual(pre.main(), 2)
                run.assert_not_called()
            with patch.object(pre.sys, "platform", "darwin"), patch.object(pre.shutil, "which", side_effect=lambda s: s):
                run.return_value.stdout = "1"
                self.assertEqual(pre.main(), 2)
                self.assertEqual(run.call_count, 1)
                self.assertEqual(run.call_args.args[0][0], "/usr/sbin/sysctl")

    def test_static_summary_reports_unverified_app_and_tool_failure(self):
        (self.base / "System/Library/Frameworks/Security.framework").mkdir(parents=True)
        versions = {"-vV": "rustc 1.92.0\nhost: aarch64-apple-darwin", "--show-sdk-path": str(self.base),
                    "--version": "v24.0.0"}
        def run(*args):
            return versions.get(args[-1], "fixture")
        with patch.object(pre, "check_cli", return_value="fixture") as cli:
            self.assertEqual(pre.inspect(run, "arm64", None, None), 0)
            self.assertIn("[未验]", self.output.getvalue())
            self.assertEqual(cli.call_count, 3)
            versions["--version"] = "v23.0.0"
            self.assertEqual(pre.inspect(run, "arm64", None, None), 1)
            versions["--version"] = "v22.12.0"
            self.assertEqual(pre.inspect(run, "arm64", None, None), 0)
            versions["-vV"] = "rustc 1.91.0\nhost: aarch64-apple-darwin"
            self.assertEqual(pre.inspect(run, "arm64", None, None), 1)
            versions["-vV"] = "rustc 1.92.0\nhost: x86_64-apple-darwin"
            self.assertEqual(pre.inspect(run, "arm64", None, None), 1)
            versions["-vV"] = "rustc 1.92.0\nhost: aarch64-apple-darwin"
            cli.side_effect = ValueError("secret-test-marker")
            self.assertEqual(pre.inspect(run, "arm64", None, None), 1)
            self.assertNotIn("secret-test-marker", self.output.getvalue())

    def test_entrypoint_limits_subprocesses_and_does_not_inherit_secrets(self):
        (self.base / "System/Library/Frameworks/Security.framework").mkdir(parents=True)
        versions = {"-vV": "rustc 1.92.0\nhost: aarch64-apple-darwin", "--show-sdk-path": str(self.base),
                    "--version": "v24.0.0"}
        calls = []

        def command(args, **kwargs):
            self.assertNotIn("ACCOUNT_SENTINEL", kwargs["env"])
            self.assertEqual(kwargs["env"]["HOME"], kwargs["cwd"])
            self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
            calls.append(Path(args[0]).name)
            return subprocess.CompletedProcess(args, 0, stdout=versions.get(args[-1], "fixture"))

        with patch.object(pre.sys, "argv", ["preflight"]), patch.object(pre.sys, "platform", "darwin"), \
             patch.object(pre.platform, "machine", return_value="arm64"), patch.object(pre, "MANAGED", {}), \
             patch.object(pre.shutil, "which", side_effect=lambda name: "/usr/bin/" + Path(name).name), \
             patch.dict(pre.os.environ, {"ACCOUNT_SENTINEL": "do-not-inherit"}), \
             patch.object(pre, "candidates", return_value=[]), patch.object(pre.subprocess, "run", command):
            self.assertEqual(pre.main(), 1)
        self.assertEqual(set(calls), {"sw_vers", "node", "npm", "rustc", "cargo", "xcode-select", "xcrun", "git"})
        for name in pre.TOOLS:
            self.assertIn("[阻塞] " + name, self.output.getvalue())


if __name__ == "__main__":
    unittest.main()
