"""Offline tests for the anonymous preview verification transport."""
from http.client import HTTPMessage
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, call, patch

spec = importlib.util.spec_from_file_location("sign", Path(__file__).with_name("preview_sign.py"))
sign = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sign)
download = sign.load("preview_download")
TAG = "v0.1.1-preview.13"
CHANNEL = "update-preview"
LOCAL = (f"ThousandPonds-Local_{TAG[1:]}_windows-x86_64.zip",
         f"ThousandPonds-Local_{TAG[1:]}_linux-x86_64.tar.gz")
TARGET = "/github-production-release-asset/1500988729/1234-ab?sig=synthetic%2Bsecret&x=2"
LINK = "https://release-assets.githubusercontent.com" + TARGET


def reply(status=200, data=b"new", *locations):
    result = io.BytesIO(data)
    result.status = status
    result.headers = HTTPMessage()
    for link in locations:
        result.headers["Location"] = link
    return result


class PublicDownload(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.path = self.root / "linux-x86_64.json"
        self.path.write_bytes(b"new")
        self.sleep = self.enterContext(patch.object(download.time, "sleep"))
        self.connect = self.enterContext(patch.object(download, "HTTPSConnection"))
        self.conn = self.connect.return_value

    def test_fixed_anonymous_targets_and_propagation_delay(self):
        self.conn.getresponse.side_effect = [reply(404), reply(200, b"old"),
                                             reply(302, b"", LINK), reply()]
        download.verify_public(CHANNEL, self.path, sign)
        self.assertEqual(self.sleep.call_args_list, [call(2), call(5)])
        self.assertEqual(self.connect.call_args_list, [call("github.com", timeout=15)] * 3 +
                         [call("release-assets.githubusercontent.com", timeout=15)])
        path = "/wsw12321/thousandponds/releases/download/update-preview/linux-x86_64.json"
        headers = {"Cache-Control": "no-cache", "User-Agent": "ThousandPonds-Updater"}
        self.assertEqual(self.conn.request.call_args_list, [call("GET", path, headers=headers)] * 3 +
                         [call("GET", TARGET, headers=headers)])
        self.assertEqual(self.conn.close.call_count, 4)

    def test_every_verified_asset_and_multiple_chunks(self):
        limits = sign.limits(TAG[1:])
        self.assertEqual(len(limits), 14)
        for name in LOCAL:
            self.assertEqual(limits[name], 192 * 1024 * 1024)
            self.assertEqual(limits[name + ".sig"], 4096)
        for name in limits:
            path = self.root / name
            body = b"x" * 65537 if name.endswith((".AppImage", ".exe", ".tar.gz", ".zip")) else b"verified"
            path.write_bytes(body)
            response = reply(200, body)
            response.headers["Content-Length"] = str(len(body))
            self.conn.getresponse.return_value = response
            download.verify_public(TAG, path, sign)
            self.assertEqual(self.conn.request.call_args.args[1],
                             f"/wsw12321/thousandponds/releases/download/{TAG}/{name}")

    def test_local_packages_and_signatures_are_versioned_downloads_only(self):
        for archive in LOCAL:
            for name in (archive, archive + ".sig"):
                path = self.root / name
                path.write_bytes(b"verified")
                for tag in (CHANNEL, "v0.1.1-preview.12"):
                    with self.subTest(tag=tag, name=name), self.assertRaises(ValueError):
                        download.verify_public(tag, path, sign)
        self.connect.assert_not_called()

    def test_reject_changed_public_local_archives_and_signatures(self):
        for archive in LOCAL:
            for name in (archive, archive + ".sig"):
                path = self.root / name
                body = b"x" * (8 if name.endswith(".sig") else 65537)
                path.write_bytes(body)
                self.conn.getresponse.side_effect = [reply(200, body[:-1] + b"y") for _ in download.RETRY]
                with self.subTest(name=name), self.assertRaises(RuntimeError):
                    download.verify_public(TAG, path, sign)

    def test_invalid_inputs_never_connect(self):
        for tag in ("v0.1.1", "../" + TAG, "update-stable", TAG + "/../", "v0.0.0-preview.0"):
            with self.assertRaises(ValueError):
                download.verify_public(tag, self.path, sign)
        for tag, name in [(CHANNEL, "SOURCE.json"), (TAG, "other.invalid"), (TAG, "ThousandPonds_1_x64-setup.exe")]:
            path = self.root / name
            path.write_bytes(b"data")
            with self.assertRaises(ValueError):
                download.verify_public(tag, path, sign)
        with patch.object(sign.release, "DOWNLOAD", "https://github.com/other/project/releases/download"):
            with self.assertRaises(ValueError):
                download.verify_public(TAG, self.path, sign)
        for body in (b"", b"x" * 65537):
            self.path.write_bytes(body)
            with self.assertRaises(ValueError):
                download.verify_public(CHANNEL, self.path, sign)
        self.connect.assert_not_called()

    def test_no_other_hosts_paths_or_additional_redirects(self):
        for link in [LINK.replace("https:", "http:"), LINK.replace(".com/", ".com.evil/"),
                     LINK.replace("://", "://user@"), LINK.replace(".com/", ".com:8443/"),
                     LINK.replace("1500988729", "1"), LINK.replace("/1234", "/sub/1234"),
                     LINK.replace("/1234", "/%2F1234"), LINK + "#fragment", LINK + "\r\nX: header"]:
            self.conn.getresponse.return_value = reply(302, b"", link)
            with self.assertRaises(RuntimeError) as caught:
                download.verify_public(CHANNEL, self.path, sign)
            self.assertNotIn("secret", str(caught.exception))
        self.conn.getresponse.return_value = reply(302, b"", LINK, LINK)
        with self.assertRaises(RuntimeError):
            download.verify_public(CHANNEL, self.path, sign)
        self.assertTrue(all(c.args == ("github.com",) for c in self.connect.call_args_list))
        self.conn.getresponse.side_effect = [reply(307, b"", LINK), reply(302, b"", LINK)]
        with self.assertRaises(RuntimeError):
            download.verify_public(CHANNEL, self.path, sign)
        self.sleep.assert_not_called()

    def test_reject_truncated_oversize_and_wrong_bytes_without_error_leaks(self):
        oversized = reply()
        oversized.headers["Content-Length"] = "4000000"
        oversized.read1 = Mock()
        self.conn.getresponse.side_effect = [oversized, reply(200, b"ne"), reply(200, b"new+"),
                                             reply(200, b"old"), reply(206), OSError(LINK)]
        with self.assertRaises(RuntimeError) as caught:
            download.verify_public(CHANNEL, self.path, sign)
        oversized.read1.assert_not_called()
        self.assertNotIn("secret", str(caught.exception))
        self.assertIsNone(caught.exception.__context__)
        self.assertEqual(self.connect.call_count, 6)

    def test_stop_after_deadline(self):
        self.conn.getresponse.return_value = reply()
        with patch.object(download.time, "monotonic", side_effect=[0, 0, 121, 121]):
            with self.assertRaises(RuntimeError):
                download.verify_public(CHANNEL, self.path, sign)
        self.sleep.assert_not_called()
        self.connect.assert_called_once()


if __name__ == "__main__":
    unittest.main()
