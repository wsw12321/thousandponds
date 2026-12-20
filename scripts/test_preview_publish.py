"""Exercise the real publication sequence with an in-memory Releases API. No network or keys."""
from copy import deepcopy
from contextlib import redirect_stdout
import hashlib
import importlib.util
from io import BytesIO, StringIO
import os
from pathlib import Path
import stat
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("publish", Path(__file__).with_name("preview_publish.py"))
pub = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pub)
SHA = "a" * 40
OLD, NEW = "1.2.3-preview.9", "1.2.3-preview.10"
TAG = "v" + NEW
NOTES = f"# 千潭阁 {NEW}\n\n验证预览发布\n"
LOCAL_FILES = [f"ThousandPonds-Local_{NEW}_{name}{suffix}"
               for name in ("windows-x86_64.zip", "linux-x86_64.tar.gz") for suffix in ("", ".sig")]


def asset(key, name, data):
    return dict(id=key, name=name, state="uploaded", size=len(data),
                digest="sha256:" + hashlib.sha256(data).hexdigest())


class Publish(unittest.TestCase):
    def setUp(self):
        self.enterContext(redirect_stdout(StringIO()))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.archive = self.root / "archive" / "verified.zip"
        self.archive.parent.mkdir()
        self.files = {n: n.encode() for n in pub.sign.limits(NEW)}
        self.files["RELEASE_NOTES.md"] = NOTES.encode()
        (self.root / (NEW + ".md")).write_text(NOTES, encoding="utf-8")
        self.pack(self.files)
        self.info = dict(source=SHA, version=NEW, artifact_id=1, receipts={"test": True},
                         artifact_digest="sha256:" + pub.sign.sha(self.archive))
        self.enterContext(patch.dict(os.environ, {"EXPECTED_ARTIFACT_ID": "1",
                               "EXPECTED_DIGEST": self.info["artifact_digest"]}, clear=True))
        self.enterContext(patch.object(pub.release, "NOTES", self.root))
        self.enterContext(patch.object(pub.release, "CLI", None))
        self.enterContext(patch.object(pub.sign.tool, "verified_cli"))
        self.enterContext(patch.object(pub.source, "resolve", return_value=self.info))
        self.verify = self.enterContext(patch.object(pub.sign, "verify"))
        self.enterContext(patch.object(pub.time, "sleep"))
        self.enterContext(patch.object(pub.gate, "get", side_effect=self.get))
        self.enterContext(patch.object(pub, "write", side_effect=self.write))
        self.enterContext(patch.object(pub, "verify_public", side_effect=self.download))
        self.reset()

    def pack(self, files):
        with zipfile.ZipFile(self.archive, "w") as z:
            for name, data in files.items():
                z.writestr(name, data)

    def reset(self):
        self.live = dict(id=1, name="千潭阁预览版更新清单", tag_name=pub.CHANNEL, body=pub.description(OLD),
                         prerelease=True, draft=False, immutable=False,
                         assets=[asset(i, n, b"old") for i, n in enumerate(pub.MANIFESTS, 10)])
        self.before = deepcopy(self.live)
        self.current = None
        self.refs = []
        self.head = SHA
        self.edits, self.downloads = [], []
        self.next_id = 20
        self.fault = None
        self.crash = False

    def step(self, name):
        if self.fault == name:
            self.fault = None
            if self.crash:
                raise InterruptedRun()
            raise OSError("Simulated lost response")

    def get(self, path):
        endpoints = {
            pub.gate.CARRIER: self.live, "/git/ref/heads/main": {"object": {"sha": self.head}},
            "/releases/tags/v" + OLD: dict(self.before, tag_name="v" + OLD),
            "/releases?per_page=20&page=1": [self.current] if self.current else [],
            "/git/matching-refs/tags/" + TAG: self.refs,
            "/releases/2": self.current, "/releases/tags/" + TAG: self.current,
            "/git/ref/tags/" + TAG: self.refs[0] if self.refs else None,
        }
        return deepcopy(endpoints[path])

    def write(self, path, method="PATCH", upload=None, **fields):
        self.assertTrue(self.verify.called)
        self.edits.append((path, method))
        if "prerelease" in fields:
            self.assertTrue(fields["prerelease"])
            self.assertEqual(fields["make_latest"], "false")
        if not path:
            self.assertEqual(method, "POST")
            self.assertTrue(fields["draft"])
            self.assertEqual((fields["tag_name"], fields["target_commitish"], fields["body"]), (TAG, SHA, NOTES))
            self.current = dict(fields, id=2, assets=[])
            return deepcopy(self.current)
        if upload:
            record = self.current if path.startswith("/2/") else self.live
            name = path.split("?name=")[1]
            self.assertEqual(method, "POST")
            self.assertEqual(path, f"/{record['id']}/assets?name={name}")
            self.assertNotIn(name, [a["name"] for a in record["assets"]])
            if record is self.current:
                self.assertTrue(record["draft"])
            else:
                self.assertEqual({n for t, n in self.downloads if t == TAG}, set(self.files))
            item = asset(self.next_id, name, upload.read_bytes())
            self.next_id += 1
            record["assets"].append(item)
            self.step("upload-" + name)
            return deepcopy(item)
        if path == "/2":
            self.assertCountEqual([a["name"] for a in self.current["assets"]], self.files)
            self.current.update(fields)
            self.refs = [{"ref": "refs/tags/" + TAG, "object": {"sha": SHA}}]
        elif path == "/1":
            self.assertEqual(fields["body"], pub.description(NEW))
            self.assertTrue(all((pub.CHANNEL, n) in self.downloads for n in pub.MANIFESTS))
            self.live.update(fields)
            self.step("commit")
        else:
            item, = [a for a in self.live["assets"] if path == f"/assets/{a['id']}"]
            if method == "DELETE":
                self.live["assets"].remove(item)
                self.step("cleanup")
            else:
                self.assertNotIn(fields["name"], [a["name"] for a in self.live["assets"]])
                item.update(fields)
                self.step("rename-" + item["name"])
                return deepcopy(item)

    def download(self, tag, path, sign):
        self.assertEqual(path.read_bytes(), self.files[path.name])
        record = {TAG: self.current, pub.CHANNEL: self.live}[tag]
        self.assertFalse(record["draft"])
        actual, = [a for a in record["assets"] if a["name"] == path.name]
        self.assertEqual(actual, asset(actual["id"], path.name, path.read_bytes()))
        self.downloads.append((tag, path.name))
        self.step("public-" + path.name if tag == TAG else "channel-" + path.name)

    def check_published(self):
        self.assertEqual(pub.publish(self.root), NEW)
        self.assertEqual(self.verify.call_args.args[1:], (NEW, SHA, self.info["receipts"]))
        self.assertEqual(self.live["body"], pub.description(NEW))
        self.assertCountEqual([a["name"] for a in self.live["assets"]], pub.MANIFESTS)
        self.assertEqual(self.downloads[-2:], [(pub.CHANNEL, n) for n in pub.MANIFESTS])

    def test_release_order_and_idempotent_retry(self):
        self.assertEqual(len(self.files), 14)
        self.assertTrue(set(LOCAL_FILES) <= self.files.keys())
        self.assertCountEqual(pub.MANIFESTS, ["windows-x86_64.json", "linux-x86_64.json"])
        self.check_published()
        self.assertEqual(self.downloads[:-2], [(TAG, n) for n in sorted(self.files)])
        self.edits.clear()
        self.check_published()
        self.assertEqual(self.edits, [])

    def test_clients_may_read_but_channel_changes_stop_the_switch(self):
        expected = {n: pub.fingerprint(asset(1, n, data)) for n, data in self.files.items()}
        channel = pub.Channel(NEW, expected)
        self.live["assets"][0]["download_count"] = 42
        self.assertEqual(channel.initial, channel.inspect())
        self.live["assets"][0]["id"] = 777
        with self.assertRaises(pub.gate.Refused):
            channel.switch(self.root, SHA)
        self.assertEqual(self.edits, [])

    def test_archive_and_signature_failures_before_writes(self):
        with patch.dict(os.environ, {"EXPECTED_ARTIFACT_ID": "2"}), self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        with patch.dict(os.environ, {"EXPECTED_DIGEST": "bad"}), self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        with patch.dict(os.environ, {"TAURI_SIGNING_PRIVATE_KEY": "test"}), self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        self.verify.side_effect = pub.release.Invalid("Bad signature")
        with self.assertRaises(pub.release.Invalid):
            pub.publish(self.root)
        link = zipfile.ZipInfo("SOURCE.json")
        link.external_attr = stat.S_IFLNK << 16
        linked = dict(self.files)
        linked[link] = linked.pop("SOURCE.json")
        for files in [{}, {**self.files, "../extra": b"invalid"}, {**self.files, "SOURCE.json": b"x" * 4097},
                      linked]:
            self.pack(files)
            digest = "sha256:" + pub.sign.sha(self.archive)
            with self.assertRaises(pub.gate.Refused):
                pub.publish(self.root)
            self.info["artifact_digest"] = os.environ["EXPECTED_DIGEST"] = digest
            with self.assertRaises(pub.gate.Refused):
                pub.publish(self.root)
        self.assertEqual(self.edits, [])
        self.verify.assert_called_once()

    def test_no_desktop_only_fallback_for_incomplete_archives(self):
        for missing in [LOCAL_FILES] + [[n] for n in LOCAL_FILES]:
            self.pack({n: data for n, data in self.files.items() if n not in missing})
            self.info["artifact_digest"] = os.environ["EXPECTED_DIGEST"] = "sha256:" + pub.sign.sha(self.archive)
            with self.subTest(missing=missing), self.assertRaises(pub.gate.Refused):
                pub.publish(self.root)
        self.assertEqual(self.edits, [])
        self.verify.assert_not_called()

    def test_bad_carrier_downgrade_or_tag_never_modified(self):
        extra = asset(55, LOCAL_FILES[0], self.files[LOCAL_FILES[0]])
        for change in ({"immutable": True}, {"body": pub.description("1.2.3-preview.11")},
                       {"assets": self.live["assets"] + [extra]},
                       {"body": "custom"}, {"tag_name": "update-stable"}, {"assets": []},
                       {"draft": True}, {"prerelease": False}):
            with self.subTest(change=change), patch.dict(self.live, change), self.assertRaises(pub.gate.Refused):
                pub.publish(self.root)
        self.head = "b" * 40
        with self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        self.head = SHA
        self.refs = [{"ref": "refs/tags/" + TAG, "object": {"sha": SHA}}]
        with self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        self.assertEqual(self.edits, [])

    def test_draft_resume_and_conflict_refusal(self):
        self.fault = "upload-SOURCE.json"
        with self.assertRaises(OSError):
            pub.publish(self.root)
        self.assertTrue(self.current["draft"])
        self.edits.clear()
        with patch.dict(self.current["assets"][0], {"size": 42}), self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        self.assertEqual(self.edits, [])
        self.check_published()
        self.edits.clear()
        with patch.dict(self.current, {"body": "changed"}), self.assertRaises(pub.gate.Refused):
            pub.publish(self.root)
        self.assertEqual(self.edits, [])

    def test_no_switch_before_all_public_files_match(self):
        for name in self.files:
            with self.subTest(name=name):
                self.reset()
                self.fault = "public-" + name
                with self.assertRaises(OSError):
                    pub.publish(self.root)
                self.assertEqual(self.live, self.before)
                self.check_published()

    def test_resume_local_upload_only_when_identical(self):
        for name in LOCAL_FILES:
            with self.subTest(name=name):
                self.reset()
                self.fault = "upload-" + name
                with self.assertRaises(OSError):
                    pub.publish(self.root)
                self.assertTrue(self.current["draft"])
                self.edits.clear()
                uploaded, = [a for a in self.current["assets"] if a["name"] == name]
                with patch.dict(uploaded, digest="sha256:" + "0" * 64), self.assertRaises(pub.gate.Refused):
                    pub.publish(self.root)
                self.assertEqual(self.edits, [])
                self.assertEqual(self.live, self.before)
                self.check_published()

    def test_interruption_and_rollback_at_each_switch_step(self):
        for crash in (False, True):
            for failure in ["commit", "cleanup"] + [
                    op + n for n in pub.MANIFESTS for op in ("upload-staged-" + NEW + "-",
                    "rename-previous-" + OLD + "-for-" + NEW + "-", "rename-", "channel-")]:
                with self.subTest(crash=crash, failure=failure):
                    self.reset()
                    self.crash, self.fault = crash, failure
                    with self.assertRaises(InterruptedRun if crash else OSError):
                        pub.publish(self.root)
                    if not crash and failure not in ("commit", "cleanup"):
                        self.assertEqual(self.live, self.before)
                    self.check_published()


class InterruptedRun(BaseException):
    """Model hard cancellation without running the error handler."""


class ReleaseTransport(unittest.TestCase):
    def test_upload_uses_verified_filename_and_length_without_redirects(self):
        with (tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {"GH_TOKEN": "synthetic"}),
              patch.object(pub, "HTTPSConnection") as tls):
            path = Path(tmp) / "SOURCE.json"
            path.write_bytes(b"{}")
            conn = tls.return_value
            response = BytesIO(b'{"id":1}')
            response.status = 201
            conn.getresponse.return_value = response
            route = "/123/assets?name=SOURCE.json"
            self.assertEqual(pub.write(route, "POST", upload=path), {"id": 1})
            self.assertEqual(tls.call_args.args, ("uploads.github.com",))
            method, url, stream, headers = conn.request.call_args.args
            self.assertEqual((method, url), ("POST", f"/repos/{pub.gate.REPOSITORY}/releases{route}"))
            self.assertTrue(stream.closed)
            self.assertEqual(headers["Content-Length"], "2")
            self.assertEqual(headers["Authorization"], "Bearer synthetic")
            response = BytesIO(b"synthetic")
            response.status = 307
            conn.getresponse.return_value = response
            with self.assertRaises(pub.gate.Refused) as err:
                pub.write("/123", draft=False)
            self.assertNotIn("synthetic", str(err.exception))
            self.assertEqual(tls.call_args.args, ("api.github.com",))
            self.assertEqual(conn.request.call_count, 2)


if __name__ == "__main__":
    unittest.main()
