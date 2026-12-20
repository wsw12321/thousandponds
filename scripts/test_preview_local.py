"""Offline packaging tests. Both native executable formats use synthetic test bytes."""
import gzip
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("preview_local", Path(__file__).resolve().with_name("preview_local.py"))
local = importlib.util.module_from_spec(spec)
spec.loader.exec_module(local)
VERSION = "0.1.1-preview.13"
SOURCE = "ab" * 20


def binary(platform, role):
    data = bytearray(256)
    if platform == "linux":
        data[:7] = b"\x7fELF\2\1\1"
        struct.pack_into("<HH", data, 16, 3, 62)
    else:
        data[:2] = b"MZ"
        struct.pack_into("<I", data, 60, 64)
        data[64:70] = b"PE\0\0d\x86"
        struct.pack_into("<HH", data, 86, 2, 0x20B)
    return bytes(data) + f"ThousandPonds-Local/{VERSION}/{SOURCE}/{role}".encode("ascii")


class LocalPackage(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch("subprocess.Popen", side_effect=AssertionError("Ran a program")))
        self.data = self.root / "bin"
        self.resources = self.data / "codex-agent"
        self.resources.mkdir(parents=True)
        self.agent = b"synthetic codex" * 100000
        for pin in ("win32-x64", "linux-x64"):
            self.enterContext(patch.dict(local.CODEX["platforms"][pin], {
                "sha256": hashlib.sha256(self.agent).hexdigest(), "size": len(self.agent),
            }))
        for notice in local.CODEX["notices"]:
            shutil.copyfile(local.HERE.parent / "desktop/src-tauri/codex-agent" / notice,
                            self.resources / notice)
        self.archive = self.root / "local.bin"
        self.output = self.root / "unpacked"

    def build(self, platform):
        self.platform = platform
        self.top = f"ThousandPonds-Local_{VERSION}_{platform}-x86_64"
        self.ext = ".exe" if platform == "windows" else ""
        self.cli = self.resources / ("codex" + self.ext)
        self.cli.write_bytes(self.agent)
        self.cli.chmod(0o755)
        for role in ("executor", "web"):
            path = self.data / ("thousandponds-" + role + self.ext)
            path.write_bytes(binary(platform, role))
            path.chmod(0o700)
        self.web = self.data / ("thousandponds-web" + self.ext)
        local.pack(self.data, self.archive, platform, VERSION, SOURCE)

    def check_package(self, platform):
        self.build(platform)
        args = (self.archive, platform, VERSION, SOURCE)
        self.assertIsNone(local.inspect(*args))
        result = local.inspect(*args, self.output)
        self.assertEqual(result, self.output / self.top)
        self.assertEqual([result], list(self.output.iterdir()))
        metadata = json.loads((result / "manifest.json").read_bytes())
        self.assertEqual((metadata["version"], metadata["source"], metadata["platform"]),
                         (VERSION, SOURCE, platform))
        self.assertEqual(metadata["codexVersion"], "0.178.0")
        self.assertEqual(len(metadata["files"]), 6)
        for name, record in metadata["files"].items():
            original = (self.data / name).read_bytes()
            self.assertEqual(record, {"size": len(original), "sha256": hashlib.sha256(original).hexdigest()})
            self.assertEqual((result / name).read_bytes(), original)
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE((result / self.web.name).stat().st_mode), 0o755)
        second = self.root / "again.bin"
        local.pack(self.data, second, platform, VERSION, SOURCE)
        self.assertEqual(second.read_bytes(), self.archive.read_bytes())
        with self.assertRaises(ValueError):
            local.inspect(*args, self.output)
        with self.assertRaises(ValueError):
            local.pack(self.data, *args)
        for version, source in [(VERSION, "0" * 40), (VERSION, SOURCE.upper()),
                                ("0.1.1-preview.14", SOURCE), ("../0.1.1-preview.13", SOURCE),
                                ("0.1.1", SOURCE), ("0.1.1-preview.99999", SOURCE)]:
            with self.subTest(version=version, source=source), self.assertRaises(ValueError):
                local.inspect(self.archive, platform, version, source)
        with patch.object(local.common, "MAX_LOCAL", 100), self.assertRaises(ValueError):
            local.inspect(*args)

    def test_windows_zip(self):
        self.check_package("windows")
        with zipfile.ZipFile(self.archive) as package:
            self.assertIsNone(package.testzip())
            self.assertEqual(len(package.namelist()), 7)

    def test_linux_tar(self):
        self.check_package("linux")
        with tarfile.open(self.archive) as package:
            self.assertEqual(len(package.getnames()), 7)

    def invalid_source(self):
        destination = self.root / "bad.bin"
        with self.assertRaises(ValueError):
            local.pack(self.data, destination, self.platform, VERSION, SOURCE)
        self.assertFalse(destination.exists())

    def test_wrong_role_architecture_origin_and_extra_files(self):
        self.build("linux")
        original = self.web.read_bytes()
        for fake in (binary("linux", "executor"), binary("windows", "web"), original + binary("linux", "executor"),
                     original.replace(b"\x3e\0", b"\xb7\0"), original.replace(b"preview.13", b"preview.11")):
            self.web.write_bytes(fake)
            self.invalid_source()
        with self.web.open("wb") as stream:
            stream.truncate(local.PROGRAM_LIMIT + 1)
        self.invalid_source()
        self.web.write_bytes(original)
        for extra in (self.data / "extra", self.resources / "extra"):
            extra.write_bytes(b"private")
            self.invalid_source()
            extra.unlink()
        self.cli.write_bytes(b"X" + self.agent[1:])
        self.invalid_source()
        self.cli.write_bytes(self.agent)
        (self.resources / "LICENSE").write_bytes(b"tampered")
        self.invalid_source()

    def test_wrong_pe_machine_or_dll(self):
        self.build("windows")
        original = self.web.read_bytes()
        for offset, value in [(68, 0xaa64), (86, 0x2002), (88, 0x10b)]:
            data = bytearray(original)
            struct.pack_into("<H", data, offset, value)
            self.web.write_bytes(data)
            self.invalid_source()

    @unittest.skipIf(os.name == "nt", "POSIX permissions and links")
    def test_reject_unsafe_source_and_destination(self):
        self.build("linux")
        for mode in (0o644, 0o777, 0o4755, 0o2755):
            self.web.chmod(mode)
            self.invalid_source()
        self.web.chmod(0o700)
        saved = self.root / "saved"
        self.web.rename(saved)
        self.web.symlink_to(saved)
        self.invalid_source()
        self.web.unlink()
        self.web.hardlink_to(saved)
        self.invalid_source()
        link = self.root / "linked"
        link.symlink_to(self.root, target_is_directory=True)
        with self.assertRaises(ValueError):
            local.inspect(link / self.archive.name, "linux", VERSION, SOURCE)
        with self.assertRaises(ValueError):
            local.inspect(self.archive, "linux", VERSION, SOURCE, link / "unpacked")

    def refused(self, data):
        self.archive.write_bytes(data)
        with self.assertRaises(ValueError):
            local.inspect(self.archive, self.platform, VERSION, SOURCE, self.output)
        self.assertFalse(self.output.exists())
        self.assertFalse((self.root / "outside").exists())

    def test_zip_entry_boundaries_and_integrity(self):
        self.build("windows")
        original = self.archive.read_bytes()
        for data in (b"extra" + original, original + b"extra", original[:-8]):
            self.refused(data)
        with zipfile.ZipFile(io.BytesIO(original)) as package:
            names = package.namelist()
            items = [package.read(name) for name in names]
        for change in ("link", "duplicate", "escape", "role", "stale", "notice", "codex", "manifest"):
            with self.subTest(change=change):
                buffer = io.BytesIO()
                with zipfile.ZipFile(buffer, "w") as out:
                    for i, (name, data) in enumerate(zip(names, items)):
                        entry = zipfile.ZipInfo(name)
                        entry.create_system = 3
                        entry.compress_type = zipfile.ZIP_DEFLATED
                        entry.external_attr = (stat.S_IFREG | (0o755 if i < 3 else 0o644)) << 16
                        if i == 0 and change == "link":
                            entry.external_attr = (stat.S_IFLNK | 0o755) << 16
                        if i == 0 and change == "escape":
                            entry.filename = "../../outside"
                        if i == 0 and change == "role":
                            data = items[1]
                        if i == 1 and change == "stale":
                            data += b"stale"
                        if (i, change) in ((2, "codex"), (3, "notice"), (6, "manifest")):
                            data = b"X" + data[1:]
                        out.writestr(entry, data)
                    if change == "duplicate":
                        with self.assertWarns(UserWarning):
                            out.writestr(names[0], items[0])
                self.refused(buffer.getvalue())

    def test_tar_links_duplicates_and_hidden_members(self):
        self.build("linux")
        original = self.archive.read_bytes()
        raw = gzip.decompress(original)
        for data in (original + gzip.compress(b"extra"), original[:-8], original + b"\0",
                     gzip.compress(raw + raw), gzip.compress(raw[:-512])):
            self.refused(data)
        for change in ("symlink", "hardlink", "mode", "escape", "duplicate", "oversized"):
            with self.subTest(change=change):
                header = tarfile.TarInfo.frombuf(raw[:512], "ascii", "strict")
                if change in ("symlink", "hardlink"):
                    header.type = tarfile.SYMTYPE if change == "symlink" else tarfile.LNKTYPE
                    header.linkname = "../../outside"
                elif change == "mode":
                    header.mode = 0o4777
                elif change == "escape":
                    header.name = "../../outside"
                elif change == "duplicate":
                    header.name = self.top + "/thousandponds-web"
                else:
                    header.size = local.PROGRAM_LIMIT + 1
                self.refused(gzip.compress(header.tobuf(tarfile.USTAR_FORMAT) + raw[512:]))


if __name__ == "__main__":
    unittest.main()
