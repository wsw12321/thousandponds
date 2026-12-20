"""Offline tests for the signing-run lookup. Git and GitHub responses are synthetic."""
from contextlib import redirect_stderr, redirect_stdout
import importlib.util
from io import StringIO
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("source", Path(__file__).with_name("preview_source.py"))
source = importlib.util.module_from_spec(spec)
spec.loader.exec_module(source)
gate, sign = source.gate, source.sign
SHA = "a" * 40
VERSION = "0.1.1-preview.13"
NAME = f"verified-preview-{VERSION}-{SHA}"
TOKEN = "synthetic-token-must-not-be-printed"
RUN = "/actions/runs/50320031168"
MAIN = "/git/ref/heads/main"


class PreviewSource(unittest.TestCase):
    def setUp(self):
        tmp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.output = tmp / "output"
        self.output.write_text("existing=yes\n")
        self.enterContext(patch.dict(os.environ, {
            "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REF": "refs/heads/main", "GITHUB_REF_TYPE": "branch", "GITHUB_RUN_ATTEMPT": "1",
            "GITHUB_REPOSITORY": gate.REPOSITORY, "GITHUB_REPOSITORY_ID": str(gate.REPOSITORY_ID),
            "GITHUB_SHA": SHA, "GITHUB_WORKFLOW_SHA": SHA, "SIGNING_RUN_ID": "50320031168",
            "GITHUB_OUTPUT": str(self.output), "GH_TOKEN": TOKEN,
        }, clear=True))
        self.enterContext(patch.object(source.sys, "argv", ["preview_source.py"]))
        self.enterContext(patch.object(sign.release, "NOTES", tmp))
        (tmp / f"{VERSION}.md").write_text(f"# 千潭阁 {VERSION}\n\n预览更新\n", encoding="utf-8")
        self.git = self.enterContext(patch.object(sign.common.subprocess, "check_output",
            side_effect=lambda args, **kw: SHA.encode() if args[1] == "rev-parse" else b""))
        repo = dict(id=gate.REPOSITORY_ID, full_name=gate.REPOSITORY, private=False, visibility="public")
        run = dict(id=50320031168, head_sha=SHA, head_branch="main")
        origin = dict(run, repository_id=repo["id"], head_repository_id=repo["id"])
        self.items = [
            dict(id=i, name=name, workflow_run=origin.copy(), expired=False, size_in_bytes=i * 100,
                 digest="sha256:" + str(i) * 64)
            # GitHub's response order is unrelated to the signed SOURCE.json order.
            for i, name in enumerate(("linux.bin", "windows.bin", NAME, "local-linux.bin", "local-windows.bin"), 1)
        ]
        self.data = {
            "": repo, MAIN: {"ref": "refs/heads/main", "object": {"type": "commit", "sha": SHA}},
            RUN: dict(run, repository=repo.copy(), head_repository=repo.copy(), event="workflow_dispatch",
                      path=".github/workflows/preview-sign.yml", run_attempt=1, status="completed", conclusion="success"),
            RUN + "/approvals": [{"environments": [{"id": 7, "name": gate.ENVIRONMENT}],
                                  "state": "approved", "user": {"id": 12}}],
            RUN + "/artifacts": {"total_count": 5, "artifacts": self.items},
        }
        self.get = self.enterContext(patch.object(gate, "get", side_effect=self.data.__getitem__))
        self.protection = self.enterContext(patch.object(gate, "protection", return_value=(7, {12})))

    def refused(self):
        log = StringIO()
        with redirect_stdout(log), redirect_stderr(log):
            self.assertEqual(source.main(), 1)
        self.assertNotIn(TOKEN, log.getvalue())
        self.assertEqual(self.output.read_text(), "existing=yes\n")

    def test_matches_signer_receipts_and_only_exports_checked_fields(self):
        metadata = sign.common.metadata(VERSION, SHA)
        expected = {
            "windows": dict(metadata, platform="windows", sha256="2" * 64, size=200),
            "linux": dict(metadata, platform="linux", sha256="1" * 64, size=100),
            "local-windows": dict(metadata, platform="local-windows", sha256="5" * 64, size=500),
            "local-linux": dict(metadata, platform="local-linux", sha256="4" * 64, size=400),
        }
        result = source.resolve()
        self.assertEqual(sign.release.encode(result["receipts"]), sign.release.encode(expected))
        self.assertEqual(result["artifact_id"], 3)
        self.assertEqual(result["run_id"], "50320031168")
        self.protection.assert_called_once_with()
        self.assertEqual([c.args[0] for c in self.get.call_args_list],
                         ["", RUN, RUN + "/approvals", RUN + "/artifacts", MAIN])
        with redirect_stdout(StringIO()):
            self.assertEqual(source.main(), 0)
        self.assertEqual(self.output.read_text(), f"existing=yes\nversion={VERSION}\nsource={SHA}\n"
                         f"run_id=50320031168\nartifact_id=3\nartifact_name={NAME}\nartifact_digest=sha256:{'3'*64}\n")

    def test_reject_invalid_dispatch_before_requests(self):
        for key, value in {
            "GITHUB_ACTIONS": "false", "GITHUB_EVENT_NAME": "push", "GITHUB_REF_TYPE": "tag",
            "GITHUB_REF": "refs/heads/dev", "GITHUB_REPOSITORY": "other/repo", "GITHUB_REPOSITORY_ID": "7",
            "GITHUB_RUN_ATTEMPT": "2", "GITHUB_SHA": "a" * 39, "GITHUB_WORKFLOW_SHA": "b" * 40, "GH_TOKEN": "",
        }.items():
            with self.subTest(key=key), patch.dict(os.environ, {key: value}):
                self.refused()
        for invalid in ("", "-1", "0", "01", "1/../2", "1\n", "２", "1" * 21):
            with self.subTest(run=invalid), patch.dict(os.environ, SIGNING_RUN_ID=invalid):
                self.refused()
        self.get.assert_not_called()

    def test_signing_identity_approval_and_stale_source(self):
        for key, bad in {
            "id": 3, "event": "push", "head_sha": "b" * 40, "head_branch": "dev", "path": "other.yml",
            "status": "in_progress", "run_attempt": 2, "conclusion": "failure",
            "repository": dict(self.data[""], id=5), "head_repository": dict(self.data[""], full_name="fork/repo"),
        }.items():
            with self.subTest(key=key), patch.dict(self.data[RUN], {key: bad}):
                self.refused()
        for env in ((8, {12}), (7, {34})):
            with patch.object(gate, "protection", return_value=env):
                self.refused()
        with patch.dict(self.data, {RUN + "/approvals": []}):
            self.refused()
        with patch.dict(self.data[""], private=True):
            self.refused()
        with patch.dict(self.data[MAIN]["object"], sha="b" * 40):
            self.refused()
        self.git.side_effect = [SHA.encode(), b"M scripts/preview_gate.py"]
        self.refused()

    def test_artifact_set_name_and_scope(self):
        for change in (dict(total_count=6), dict(artifacts=self.items[:-1]),
                       dict(total_count=3, artifacts=self.items[:3])):
            with patch.dict(self.data[RUN + "/artifacts"], change):
                self.refused()
        for item in self.items:
            if item["name"] != NAME:
                for change in (dict(id=3), dict(name=NAME), dict(name="unknown")):
                    with self.subTest(item=item["name"], change=change), patch.dict(item, change):
                        self.refused()
            for key, value in dict(id=5, head_branch="dev", head_sha="b" * 40,
                                   repository_id=8, head_repository_id=9).items():
                with self.subTest(item=item["name"], key=key), patch.dict(item["workflow_run"], {key: value}):
                    self.refused()
        for name in (NAME + "\n", NAME[:-1], NAME.replace(SHA, "b" * 40), "windows.bin",
                     NAME.replace(VERSION, "0.1.1"), NAME.replace(VERSION, "0.1.1-preview.0"),
                     NAME.replace(VERSION, "65536.0.0-preview.1"), NAME.replace(VERSION, "../other")):
            with self.subTest(name=name), patch.dict(self.items[2], name=name):
                self.refused()

    def test_package_limits_are_independent_of_the_signed_container(self):
        mib = 1024 * 1024
        limits = {"windows.bin": 128 * mib, "linux.bin": 256 * mib,
                  "local-windows.bin": 192 * mib, "local-linux.bin": 192 * mib}
        limits[NAME] = sum(limits.values()) + mib
        self.assertEqual(source.MAX_ARCHIVE, limits[NAME])
        for item in self.items:
            item["size_in_bytes"] = limits[item["name"]]
        self.assertEqual(source.resolve()["artifact_name"], NAME)
        for item in self.items:
            with self.subTest(name=item["name"]), patch.dict(item, size_in_bytes=item["size_in_bytes"] + 1):
                self.refused()

    def test_untrusted_metadata_and_redacted_errors(self):
        for item in self.items:
            for change in (dict(expired=True), dict(expired=0), dict(id=True), dict(digest=TOKEN),
                           dict(digest=item["digest"] + "\n"), dict(size_in_bytes=0),
                           dict(size_in_bytes=True)):
                with self.subTest(name=item["name"], change=change), patch.dict(item, change):
                    self.refused()
        self.get.side_effect = OSError(TOKEN)
        self.refused()


if __name__ == "__main__":
    unittest.main()
