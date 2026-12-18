"""Unit tests for preview metadata and pinned release-only public keys."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("common", Path(__file__).with_name("preview_common.py"))
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)


class PublicKeys(unittest.TestCase):
    def test_exact_binary_ids_and_channel_order(self):
        keys = c.keys()
        self.assertEqual([c.release.public_key(keys[k])[2:10][::-1].hex() for k in ("stable", "preview")],
                         ["68346848678e9acd", "d17a03605312bc69"])
        with patch.dict(c.release.os.environ, {"THOUSANDPONDS_PREVIEW_PUBKEY": "untrusted"}):
            self.assertEqual(c.keys(), keys)

    def test_no_swapping_duplicates_or_unpinned_keys(self):
        keys = c.keys()
        a, b = keys["stable"], keys["preview"]
        spoof = c.release.b64(c.release.decode(b).replace(b"D17A03605312BC69", b"68346848678E9ACD"))
        with tempfile.TemporaryDirectory() as tmp, patch.object(c, "HERE", Path(tmp)):
            path = Path(tmp) / "preview_keys.json"
            for bad in ({"stable": a}, {"stable": b, "preview": a}, {"stable": a, "preview": a},
                        {**keys, "other": a}, {**keys, "preview": spoof}, {**keys, "preview": "?"}):
                path.write_text(json.dumps(bad))
                with self.assertRaises(ValueError):
                    c.keys()
            path.write_text(json.dumps(keys)[:-1] + ',"preview":"' + b + '"}')
            with self.assertRaises(ValueError):
                c.keys()

    def test_receipt_rejects_wrong_commit_platform_and_version(self):
        sha = "a" * 40
        with patch.object(c.subprocess, "check_output", side_effect=lambda args, **kw:
                          sha.encode() if args[1] == "rev-parse" else b""):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "windows.bin"
                path.write_bytes(b"MZdummy")
                valid = "0.1.1-preview.1"
                self.assertEqual(c.receipt(path, "windows", valid, sha)["size"], 7)
                for args in (("linux", valid, sha), ("windows", valid, "b" * 40),
                             ("windows", "0.1.1", sha), ("windows", valid, "HEAD")):
                    with self.assertRaises(ValueError):
                        c.receipt(path, *args)
        with patch.object(c.subprocess, "check_output", side_effect=[sha.encode(), b"M trusted-tools"]):
            with self.assertRaises(ValueError):
                c.metadata(valid, sha)


if __name__ == "__main__":
    unittest.main()
