"""Pack or statically verify a native local preview. No program from the archive is run."""
import argparse
import gzip
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shutil
import stat
import struct
import tarfile
import tempfile
import zipfile
import zlib

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("preview_common", HERE / "preview_common.py")
common = importlib.util.module_from_spec(spec)
spec.loader.exec_module(common)
require = common.require
CODEX = json.loads((HERE / "codex.json").read_bytes())
PROGRAM_LIMIT = 64 * 1024 * 1024
TEXT_LIMIT = 32 * 1024
BLOCK = 1024 * 1024
MANIFEST = "manifest.json"


def layout(platform, version, source):
    match = common.release.VERSION.fullmatch(version)
    require(match and match[4] and all(int(n) <= 65535 for n in match.groups()),
            "Expected a preview version")
    require(platform in ("windows", "linux") and re.fullmatch("[0-9a-f]{40}", source),
            "Expected a native platform and exact source commit")
    windows = platform == "windows"
    suffix = ".exe" if windows else ""
    pin = CODEX["platforms"]["win32-x64" if windows else "linux-x64"]
    # Order and modes are part of the format. No directories or links are stored.
    files = {f"thousandponds-{role}{suffix}": (0o755, PROGRAM_LIMIT, None)
             for role in ("executor", "web")}
    files[f"codex-agent/codex{suffix}"] = (0o755, pin["size"], pin["sha256"])
    for name, digest in CODEX["notices"].items():
        files[f"codex-agent/{name}"] = (0o644, TEXT_LIMIT, digest)
    files[MANIFEST] = (0o644, TEXT_LIMIT, None)
    return f"ThousandPonds-Local_{version}_{platform}-x86_64", files


def regular(path, directory=False):
    info = path.lstat()
    require(not getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            and (stat.S_ISDIR(info.st_mode) if directory else
                 stat.S_ISREG(info.st_mode) and info.st_nlink == 1),
            "Expected local files and directories without links")
    return info


def parents(path):
    for parent in reversed(path.absolute().parents):
        regular(parent, directory=True)


def fresh(path):
    parents(path)
    require(not os.path.lexists(path), "Use a new output path")


def check_program(data, platform, role, version, source):
    if platform == "linux":
        require(common.release.x86_64_elf(data), "Expected an x86-64 Linux executable")
    else:
        require(len(data) >= 64 and data[:2] == b"MZ", "Expected a Windows executable")
        pe, = struct.unpack_from("<I", data, 60)
        require(64 <= pe <= len(data) - 26 and data[pe:pe+6] == b"PE\0\0d\x86"
                and data[pe+24:pe+26] == b"\x0b\x02"
                and int.from_bytes(data[pe+22:pe+24], "little") & 0x2002 == 2,
                "Expected a native x86-64 PE32+ executable")
    marker = f"ThousandPonds-Local/{version}/{source}/{role}".encode("ascii")
    require(marker in data and data.count(b"ThousandPonds-Local/") == data.count(marker),
            "Local executable version, source or role mismatch")


def manifest(directory, files, platform, version, source, *, unpacked=False):
    regular(directory, directory=True)
    regular(directory / "codex-agent", directory=True)
    names = {p.name for p in directory.iterdir() if p.name != "codex-agent"}
    names.update(f"codex-agent/{p.name}" for p in (directory / "codex-agent").iterdir())
    require(names == (set(files) if unpacked else set(files) - {MANIFEST}),
            "Extra or missing local package files")
    records = {}
    for name, (mode, limit, pin) in files.items():
        if name == MANIFEST:
            continue
        path = directory / name
        info = regular(path)
        require(0 < info.st_size <= limit, "Invalid local resource size")
        if os.name != "nt":
            valid_mode = info.st_mode & 0o100 if mode == 0o755 else not info.st_mode & 0o111
            require(not info.st_mode & 0o7022 and valid_mode,
                    "Unexpected local resource permissions")
        with path.open("rb") as stream:
            if pin:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
                require(digest == pin and (mode != 0o755 or info.st_size == limit),
                        "Codex binary or notice mismatch")
            else:
                data = stream.read(limit + 1)
                require(len(data) == info.st_size, "Executable size changed")
                role = Path(name).stem.removeprefix("thousandponds-")
                check_program(data, platform, role, version, source)
                digest = hashlib.sha256(data).hexdigest()
        records[name] = {"size": info.st_size, "sha256": digest}
    metadata = {"version": version, "source": source, "platform": platform, "arch": "x86_64",
                "codexVersion": CODEX["version"], "files": records}
    return (json.dumps(metadata, sort_keys=True, indent=2) + "\n").encode("ascii")


def tar_entry(name, size, mode):
    info = tarfile.TarInfo(name)
    info.size, info.mode = size, mode
    return info


def pack(directory, archive, platform, version, source):
    """Create a fresh, deterministic ZIP (Windows) or tar.gz (Linux)."""
    top, files = layout(platform, version, source)
    fresh(archive)
    parents(directory)
    metadata = manifest(directory, files, platform, version, source)

    def content(name):
        return io.BytesIO(metadata) if name == MANIFEST else (directory / name).open("rb")

    with tempfile.TemporaryDirectory(dir=archive.parent) as temp:
        staged = Path(temp) / "archive"
        if platform == "windows":
            with zipfile.ZipFile(staged, "x", allowZip64=False) as package:
                for name, (mode, _, _) in files.items():
                    entry = zipfile.ZipInfo(f"{top}/{name}")
                    entry.create_system = 3
                    entry.external_attr = (stat.S_IFREG | mode) << 16
                    entry.compress_type = zipfile.ZIP_DEFLATED
                    with content(name) as src, package.open(entry, "w") as dst:
                        shutil.copyfileobj(src, dst, BLOCK)
        else:
            with staged.open("xb") as raw, gzip.GzipFile(
                filename="", fileobj=raw, mode="wb", compresslevel=6, mtime=0
            ) as gz, tarfile.open(mode="w", fileobj=gz, format=tarfile.USTAR_FORMAT) as package:
                for name, (mode, _, _) in files.items():
                    with content(name) as src:
                        size = src.seek(0, io.SEEK_END)
                        src.seek(0)
                        package.addfile(tar_entry(f"{top}/{name}", size, mode), src)
        require(staged.stat().st_size <= common.MAX_LOCAL, "Oversized local archive")
        staged.rename(archive)


def inflate(src, length, dst, limit, *, gzip_stream=False):
    # Exactly one bounded stream. Reject hidden bytes after the end of a deflate
    # stream and entries whose declared uncompressed length truncates the data.
    decoder = zlib.decompressobj(31 if gzip_stream else -15)
    crc = 0
    while length:
        chunk = src.read(min(BLOCK, length))
        require(chunk, "Truncated compressed data")
        length -= len(chunk)
        while chunk:
            data = decoder.decompress(chunk, BLOCK)
            require(not decoder.unused_data and dst.tell() + len(data) <= limit,
                    "Trailing or oversized compressed data")
            dst.write(data)
            crc = zlib.crc32(data, crc)
            chunk = decoder.unconsumed_tail
    require(decoder.eof, "Incomplete compressed data")
    return crc


def unpack_zip(raw, size, root, files):
    # Bound the central directory before letting ZipFile parse it. This format
    # has no ZIP64, comments, extra fields, prefix, data descriptors or gaps.
    count = len(files)
    central = sum(46 + len(root.name) + 1 + len(name) for name in files)
    offset = size - 22 - central
    require(offset > 0, "Missing ZIP directory")
    # ZipFile also probes for a ZIP64 locator immediately before the trailer.
    last_name = f"{root.name}/{MANIFEST}".encode("ascii")
    raw.seek(-22 - len(last_name), io.SEEK_END)
    require(raw.read(len(last_name)) == last_name, "Unexpected ZIP trailer")
    require(raw.read() == struct.pack("<4s4H2IH", b"PK\x05\x06", 0, 0, count, count,
                                     central, offset, 0), "Unexpected ZIP directory")
    with zipfile.ZipFile(raw) as package:
        raw.seek(0)
        for info, (name, (mode, limit, _)) in zip(package.infolist(), files.items(), strict=True):
            require(info.orig_filename == f"{root.name}/{name}" and info.create_system == 3
                    and info.external_attr == (stat.S_IFREG | mode) << 16
                    and info.compress_type == zipfile.ZIP_DEFLATED and not info.flag_bits
                    and not info.extra and not info.comment and raw.tell() == info.header_offset
                    and 0 < info.file_size <= limit and 0 < info.compress_size <= offset,
                    "Unexpected ZIP entry")
            header = info.FileHeader()
            require(raw.read(len(header)) == header, "Mismatched ZIP headers")
            with (root / name).open("xb") as dst:
                crc = inflate(raw, info.compress_size, dst, info.file_size)
                require(dst.tell() == info.file_size and crc == info.CRC, "ZIP size or CRC mismatch")
        require(raw.tell() == offset, "Unexpected bytes before ZIP directory")


def unpack_tar(raw, size, root, files):
    require(raw.read(4) == b"\x1f\x8b\x08\0", "Unexpected gzip header")
    raw.seek(0)
    limit = sum(limit + 1024 for _, limit, _ in files.values()) + 2 * tarfile.RECORDSIZE
    with tempfile.TemporaryFile(dir=root.parent) as tar:
        inflate(raw, size, tar, limit, gzip_stream=True)
        tar.seek(0)
        # Validate each exact USTAR header before reading its payload. No PAX
        # overrides, sparse files, link targets or arbitrary paths are interpreted.
        for name, (mode, limit, _) in files.items():
            header = tar.read(512)
            length = tarfile.TarInfo.frombuf(header, "ascii", "strict").size
            expected = tar_entry(f"{root.name}/{name}", length, mode)
            require(0 < length <= limit and header == expected.tobuf(tarfile.USTAR_FORMAT),
                    "Unexpected tar entry")
            with (root / name).open("xb") as dst:
                remaining = length
                while remaining:
                    data = tar.read(min(remaining, BLOCK))
                    require(data, "Truncated tar entry")
                    dst.write(data)
                    remaining -= len(data)
            require(tar.read(-length % 512) == bytes(-length % 512), "Unexpected tar padding")
        padding = 1024 + (-(tar.tell() + 1024) % tarfile.RECORDSIZE)
        require(tar.read(padding + 1) == bytes(padding), "Unexpected tar trailer")


def inspect(archive, platform, version, source, output=None):
    """Verify all entries and optionally return the new directory containing the binaries."""
    top, files = layout(platform, version, source)
    parents(archive)
    size = regular(archive).st_size
    require(0 < size <= common.MAX_LOCAL, "Unexpected local archive size")
    if output is not None:
        fresh(output)
    with tempfile.TemporaryDirectory(dir=output.parent if output is not None else None) as temp:
        stage = Path(temp) / "verified"
        root = stage / top
        (root / "codex-agent").mkdir(parents=True)
        try:
            with archive.open("rb") as raw:
                unpack = unpack_zip if platform == "windows" else unpack_tar
                unpack(raw, size, root, files)
        except (zipfile.BadZipFile, tarfile.TarError, zlib.error, struct.error) as exc:
            raise common.release.Invalid("Invalid local archive") from exc
        for name, (mode, _, _) in files.items():
            (root / name).chmod(mode)
        expected = manifest(root, files, platform, version, source, unpacked=True)
        require((root / MANIFEST).read_bytes() == expected, "Local package manifest mismatch")
        if output is not None:
            stage.rename(output)
            return output / top


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--output", type=Path, help="New directory for the verified package")
    parser.add_argument("--platform", choices=("windows", "linux"), required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--source", required=True)
    args = parser.parse_args()
    try:
        result = inspect(args.input, args.platform, args.version, args.source, args.output)
        if result is not None:
            print(result.absolute())
    except (ValueError, OSError) as error:
        parser.error(str(error))
