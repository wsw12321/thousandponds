"""Offline CLI tests. Every HTTPS connection and workflow variable is synthetic."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import importlib.util
from io import BytesIO, StringIO
import json
from pathlib import Path
from types import SimpleNamespace
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("preview_gate", Path(__file__).with_name("preview_gate.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

SHA = "a" * 40
TOKEN = "synthetic-token-must-not-be-printed"
ROOT = "/repos/wsw12321/thousandponds"
ENV = "/environments/release-preview"
POLICY = ENV + "/deployment-branch-policies"
REVIEWS = "/actions/runs/123/approvals"
HEAD = "/git/ref/heads/main"
CARRIER = "/releases/tags/update-preview"


class PreviewGate(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.output = Path(temp.name) / "out"
        self.env = {
            "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
            "GITHUB_REF": "refs/heads/main", "GITHUB_REF_TYPE": "branch",
            "GITHUB_REPOSITORY": "wsw12321/thousandponds", "GITHUB_REPOSITORY_ID": "1500988729",
            "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1",
            "GITHUB_SHA": SHA, "GITHUB_WORKFLOW_SHA": SHA, "EXPECTED_SHA": SHA,
            "GH_TOKEN": TOKEN, "STAGING_APPROVED": "true", "EXPECTED_ENVIRONMENT_ID": "7",
            "GITHUB_OUTPUT": str(self.output),
        }
        self.data = {
            "": {"id": 1500988729, "full_name": "wsw12321/thousandponds",
                 "private": False, "visibility": "public"},
            CARRIER: 404,
            ENV: {"id": 7, "name": "release-preview",
                  "deployment_branch_policy": {"custom_branch_policies": True, "protected_branches": False},
                  "protection_rules": [{"type": "required_reviewers", "reviewers": [
                      {"type": "User", "reviewer": {"id": 12}}]}]},
            POLICY: {"total_count": 1, "branch_policies": [{"name": "main", "type": "branch"}]},
            REVIEWS: [{"state": "approved", "environments": [{"id": 7, "name": "release-preview"}],
                       "user": {"id": 12}}],
            HEAD: {"ref": "refs/heads/main", "object": {"type": "commit", "sha": SHA}},
        }
        self.calls = []

    def request(self, method, path, *, headers):
        self.assertEqual(method, "GET")
        self.assertTrue(path.startswith(ROOT))
        self.assertEqual(headers["Authorization"], "Bearer " + TOKEN)
        self.assertNotIn(TOKEN, path)
        self.calls.append(path[len(ROOT):])

    def response(self):
        data = self.data[self.calls[-1]]
        if isinstance(data, Exception):
            raise data
        if type(data) is int:
            return SimpleNamespace(status=data, read=BytesIO(TOKEN.encode()).read,
                                   headers={"Location": "https://example.invalid/"})
        body = data if isinstance(data, bytes) else json.dumps(data).encode()
        return SimpleNamespace(status=200, read=BytesIO(body).read)

    def invoke(self, mode="check", *, success=False):
        self.calls.clear()
        log = StringIO()
        self.output.write_text("existing=yes\n")
        with (patch.object(gate, "os", SimpleNamespace(environ=self.env)),
              patch.object(gate.sys, "argv", ["preview_gate.py", mode]),
              patch.object(gate.http.client, "HTTPSConnection") as tls,
              redirect_stdout(log), redirect_stderr(log)):
            tls.return_value.request.side_effect = self.request
            tls.return_value.getresponse.side_effect = self.response
            status = gate.main()
            for call in tls.call_args_list:
                self.assertEqual(call.args, ("api.github.com",))
                self.assertGreater(call.kwargs["timeout"], 0)
            self.assertEqual(tls.call_count, tls.return_value.close.call_count)
        self.assertNotIn(TOKEN, log.getvalue())
        self.assertEqual(status, 0 if success else 1, log.getvalue())
        self.assertEqual(self.output.read_text(), "existing=yes\n" +
                         ("environment_id=7\n" if success and mode == "check" else ""))

    def test_first_carrier_and_existing_mutable_carrier(self):
        self.env.pop("EXPECTED_ENVIRONMENT_ID")
        self.invoke(success=True)
        self.assertEqual(self.calls, ["", CARRIER, ENV, POLICY, HEAD])
        self.data[CARRIER] = {"tag_name": "update-preview", "immutable": False}
        self.env["EXPECTED_ENVIRONMENT_ID"] = "7"
        self.invoke("approved", success=True)
        self.assertEqual(self.calls, ["", CARRIER, ENV, POLICY, REVIEWS, HEAD])

    def test_reject_invalid_context_before_network(self):
        for name, value in {
            "GITHUB_ACTIONS": "false", "GITHUB_EVENT_NAME": "pull_request",
            "GITHUB_REF": "refs/tags/main", "GITHUB_REF_TYPE": "tag",
            "GITHUB_REPOSITORY": "another/thousandponds", "GITHUB_REPOSITORY_ID": "999",
            "GITHUB_RUN_ATTEMPT": "2", "STAGING_APPROVED": "True", "GH_TOKEN": "",
            "GITHUB_RUN_ID": "../7", "GITHUB_SHA": "b" * 40, "GITHUB_WORKFLOW_SHA": "b" * 40,
            "EXPECTED_SHA": "a" * 39,
        }.items():
            with self.subTest(name=name), patch.dict(self.env, {name: value}):
                self.invoke()
                self.assertFalse(self.calls)
        self.invoke("unknown")
        self.assertFalse(self.calls)

    def test_untrusted_repo_or_stale_commit(self):
        for name, changes in [
            ("", {"private": True}), ("", {"visibility": "internal"}), ("", {"id": 8}),
            ("", {"full_name": "another/thousandponds"}), (HEAD, {"ref": "refs/tags/main"}),
            (HEAD, {"object": {"type": "commit", "sha": "b" * 40}}),
            (HEAD, {"object": {"type": "tag", "sha": SHA}}),
        ]:
            with self.subTest(changes=changes), patch.dict(self.data[name], changes):
                self.invoke("approved")

    def test_no_redirect_credential_echo_or_ambiguous_api_data(self):
        for status in (301, 302, 303, 307, 308, 401, 403, 429, 500):
            with self.subTest(status=status), patch.dict(self.data, {CARRIER: status}):
                self.invoke()
                self.assertEqual(self.calls, ["", CARRIER])
        for value in (404, None, [], {}, b"invalid", b" " * gate.MAX_RESPONSE + b"{}", OSError(TOKEN)):
            with patch.dict(self.data, {ENV: value}):
                self.invoke()

    def test_immutable_or_unknown_carrier(self):
        for entry in ({"immutable": True}, {}, {"immutable": 0}, {"tag_name": "other", "immutable": False}):
            self.data[CARRIER] = {"tag_name": "update-preview", **entry}
            self.invoke()

    def test_environment_must_be_protected(self):
        for changes in (
            {"name": "other"}, {"id": True}, {"id": 0}, {"deployment_branch_policy": None},
            {"deployment_branch_policy": {"protected_branches": True, "custom_branch_policies": False}},
            {"protection_rules": []}, {"protection_rules": [{"type": "wait_timer"}]},
            {"protection_rules": [{"type": "required_reviewers", "reviewers": []}]},
            {"protection_rules": [{"type": "required_reviewers",
                                   "reviewers": [{"type": "Team", "reviewer": {"id": 12}}]}]},
        ):
            with self.subTest(changes=changes), patch.dict(self.data[ENV], changes):
                self.invoke()
        for changes in ({"total_count": 2}, {"branch_policies": []},
                        {"branch_policies": [{"type": "tag", "name": "main"}]},
                        {"branch_policies": [{"name": "main"}]},
                        {"branch_policies": [{"type": "branch", "name": "main*"}]}):
            with self.subTest(changes=changes), patch.dict(self.data[POLICY], changes):
                self.invoke()

    def test_current_run_approval_and_environment_identity(self):
        good = deepcopy(self.data[REVIEWS][0])
        for changes in ({"state": "rejected"}, {"state": "bypassed"}, {"user": {"id": 25}},
                        {"environments": [{"name": "release-preview", "id": 8}]},
                        {"environments": [{"name": "other", "id": 7}]}, {"environments": []}):
            with self.subTest(changes=changes):
                self.data[REVIEWS] = [{**good, **changes}]
                self.invoke("approved")
        for reviews in ([], 404, [good, {**good, "state": "rejected"}]):
            self.data[REVIEWS] = reviews
            self.invoke("approved")
        self.data[REVIEWS] = [good]
        self.env["EXPECTED_ENVIRONMENT_ID"] = "8"
        self.invoke("approved")
        self.env.pop("EXPECTED_ENVIRONMENT_ID")
        self.invoke("approved")


if __name__ == "__main__":
    unittest.main()
