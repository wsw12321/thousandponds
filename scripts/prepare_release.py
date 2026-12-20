#!/usr/bin/env python3
"""Check release notes or prepare a signed NSIS or AppImage update locally. No publication."""
import argparse
import base64
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CODEX_PINS = ROOT / "scripts/codex.json"
CLI = ROOT / "desktop/node_modules/@tauri-apps/cli/tauri.js"
NOTES = ROOT / "release-notes"
MAX_NOTES = 16_384
MAX_INSTALLER = 128 * 1024 * 1024
MAX_APPIMAGE = 256 * 1024 * 1024
PRODUCT = "千潭阁"
APP_ID = "com.water555.thousandponds"
DOWNLOAD = "https://github.com/wsw12321/thousandponds/releases/download"
KEY = "TAURI_SIGNING_PRIVATE_KEY"
PASSWORD = "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"
CHANNELS = ("stable", "preview")
NUM = r"(0|[1-9][0-9]{0,4})"
VERSION = re.compile(rf"{NUM}\.{NUM}\.{NUM}(?:-preview\.([1-9][0-9]{{0,4}}))?")
PLACEHOLDER = re.compile(
    r"\b(?:TODO|TBD|FIXME|CHANGEME|PLACEHOLDER|TEMPLATE|X\.Y\.Z)\b|待填写|待补充|请替换|\{\{|\]\(",
    re.I,
)


class Invalid(ValueError):
    """Only fixed, non-secret error text may be displayed to the operator."""


def require(condition, message):
    if not condition:
        raise Invalid(message)


def read_file(path, limit):
    require(not path.is_symlink() and path.is_file() and 0 < path.stat().st_size <= limit,
            "Expected a regular, non-empty file within the size limit")
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    require(0 < len(data) <= limit, "Invalid file length")
    return data


def read_notes(version, channel, source=None):
    match = VERSION.fullmatch(version)
    require(match and all(int(n or 0) <= 65535 for n in match.groups())
            and channel == ("preview" if match[4] else "stable"),
            "Version must match channel and the supported numeric range")
    path = source if source is not None else NOTES / (version + ".md")
    notes = read_file(path, MAX_NOTES).decode("utf-8").replace("\r\n", "\n")
    title, _, body = notes.partition("\n")
    require(title == f"# {PRODUCT} {version}", "Notes title must match the product and exact version")
    require(any(c.isalnum() for line in body.splitlines() if not line.lstrip().startswith("#")
                for c in line) and not PLACEHOLDER.search(notes),
            "Supply release content and remove template markers and embedded links")
    require("<" not in notes and all(c == "\n" or c.isprintable() for c in notes),
            "Use plain UTF-8 text with safe Markdown and no HTML or control characters")
    return notes


def b64(data):
    return base64.b64encode(data).decode("ascii")


def decode(text):
    raw = base64.b64decode(text, validate=True)
    require(b64(raw) == text, "Noncanonical base64")
    return raw


def public_key(value):
    lines = decode(value).decode("ascii").splitlines()
    require(len(lines) == 2 and lines[0].startswith("untrusted comment: minisign public key: "),
            "Expected a Tauri public key")
    key = decode(lines[1])
    require(len(key) == 42 and key[:2] == b"Ed" and any(key[10:]), "Invalid updater public key")
    return key


def configured_keys():
    keys = {c: os.environ.get(f"THOUSANDPONDS_{c.upper()}_PUBKEY", "").strip() for c in CHANNELS}
    require(all(keys.values()), "Both channel public keys are required")
    stable, preview = (public_key(keys[c]) for c in CHANNELS)
    require(stable[2:10] != preview[2:10] and stable[10:] != preview[10:],
            "Channels must use distinct key pairs")
    return keys


def tool_env():
    # Never inherit alternate key paths, Node preload flags or unrelated secrets.
    names = ("PATH", "SystemRoot", "WINDIR", "ProgramFiles", "TEMP", "TMP", "TMPDIR",
             "HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA")
    return {name: os.environ[name] for name in names if name in os.environ}


def node():
    require(CLI.is_file(), "Install the pinned desktop dependencies first")
    return node_runtime()


def node_runtime():
    # Avoid the implicit current-directory search on Windows.
    if os.name == "nt":
        binary = next((p for folder in os.get_exec_path() if Path(folder).is_absolute()
                       and (p := Path(folder) / "node.exe").is_file()), None)
    else:
        binary = shutil.which("node")
    require(binary, "Install Node first")
    return binary


def verify_resources(path, version, *, desktop=False):
    # Windows supplies the localized version table. Never run or load the installer as code.
    winver = ctypes.WinDLL("version.dll", winmode=0x800)  # LOAD_LIBRARY_SEARCH_SYSTEM32
    size = winver.GetFileVersionInfoSizeW(str(path), None)
    require(0 < size <= 1024 * 1024, "Installer version information is missing")
    buf = ctypes.create_string_buffer(size)
    require(winver.GetFileVersionInfoW(str(path), 0, size, buf), "Cannot read PE version resource")

    def query(name):
        ptr, length = ctypes.c_void_p(), ctypes.c_uint()
        require(winver.VerQueryValueW(buf, name, ctypes.byref(ptr), ctypes.byref(length))
                and ptr.value and length.value, "Incomplete PE version resource")
        return ptr, length.value

    ptr, length = query(r"\VarFileInfo\Translation")
    require(length % 4 == 0, "Invalid PE language table")
    fields = {"ProductVersion": version, "FileVersion": version}
    if not desktop:
        fields["ProductName"] = PRODUCT
    for lang, page in struct.iter_unpack("<HH", ctypes.string_at(ptr, length)):
        for key, expected in fields.items():
            field, count = query(rf"\StringFileInfo\{lang:04x}{page:04x}\{key}")
            require(count <= 128 and ctypes.wstring_at(field, count).rstrip("\0") == expected,
                    "Installer product or version does not match")


def check_program(app, keys, *, local_fixture=False):
    # The NSIS bootstrapper itself can be PE32. Inspect the packaged desktop executable.
    require(len(app) >= 64 and app[:2] == b"MZ", "Desktop executable missing")
    pe, = struct.unpack_from("<I", app, 60)
    require(app[pe:pe + 6] == b"PE\0\0\x64\x86" and APP_ID.encode() in app,
            "Expected the ThousandPonds x86_64 executable")
    check_updater(app, keys, b"update-fixture", local_fixture)


def check_updater(app, keys, fixture_marker, local_fixture):
    # These are the distinct runtime constants for the two mutually exclusive
    # transports. Refuse a test build even if both expected keys are present.
    require((b"ThousandPonds-Updater" in app) != local_fixture and
            (fixture_marker in app) == local_fixture, "Unexpected updater transport")
    require(all(value.encode("ascii") in app for value in keys.values()),
            "Packaged application is missing one or both channel public keys")


def read_member(command, limit, *, digest=None):
    # Never write paths chosen by the archive. Hash large resources incrementally.
    with subprocess.Popen(command, env=tool_env(), stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
        try:
            if digest is not None:
                actual = hashlib.sha256()
                size = 0
                while chunk := process.stdout.read(1024 * 1024):
                    size += len(chunk)
                    require(size <= limit, "Oversized Codex resource")
                    actual.update(chunk)
                require(process.wait(timeout=30) == 0 and actual.hexdigest() == digest,
                        "Missing or incorrect bundled Codex program or license")
                return
            program = process.stdout.read(limit + 1)
            require(len(program) <= limit and process.wait(timeout=30) == 0, "Invalid installer contents")
            return program
        finally:
            if process.poll() is None:
                process.kill()


def check_codex(command, *, windows):
    # Re-read the actual installer, independently of the build runner's cache.
    pins = json.loads(CODEX_PINS.read_bytes())
    pin = pins["platforms"]["win32-x64" if windows else "linux-x64"]
    prefix = "codex-agent\\" if windows else f"usr/lib/{PRODUCT}/codex-agent/"
    # linuxdeploy rewrites ELF RUNPATHs under usr/lib. Keep the vendor
    # executable in libexec so verification remains byte-identical.
    binary = prefix + "codex.exe" if windows else "usr/libexec/thousandponds/codex-agent/codex"
    read_member([*command, binary], pin["size"], digest=pin["sha256"])
    for notice, digest in pins["notices"].items():
        read_member([*command, prefix + notice], 64 * 1024, digest=digest)


def check_installer(path, version, keys, *, local_fixture=False):
    with path.open("rb") as setup:
        require(setup.read(2) == b"MZ", "The installer is not a Windows executable")
    config = ROOT / "desktop/src-tauri"
    app = json.loads((config / "tauri.conf.json").read_bytes())
    bundle = json.loads((config / "tauri.windows.conf.json").read_bytes())["bundle"]
    require(app["identifier"] == APP_ID and app["productName"] == PRODUCT
            and bundle["targets"] == ["nsis"] and bundle["windows"]["nsis"]["installMode"] == "currentUser"
            and bundle["windows"]["allowDowngrades"] is False,
            "Expected the current-user NSIS configuration with downgrades disabled")
    verify_resources(path, version)
    seven = Path(os.environ["ProgramFiles"]) / "7-Zip/7z.exe"
    require(seven.is_absolute() and seven.is_file(), "Install 7-Zip under Program Files to inspect NSIS")
    extract = [seven, "x", "-tnsis", "-so", "--", path]
    program = read_member([*extract, "thousandponds.exe"], 2 * MAX_INSTALLER)
    check_program(program, keys, local_fixture=local_fixture)
    check_codex(extract, windows=True)
    # GetFileVersionInfoW reads metadata without loading executable code.
    # Use a fixed filename in our new staging directory, outside the output.
    desktop = path.parent.parent / "desktop.exe"
    with desktop.open("xb") as f:
        f.write(program)
    verify_resources(desktop, version, desktop=True)


def x86_64_elf(data):
    return (len(data) >= 64 and data.startswith(b"\x7fELF\x02\x01\x01")
            and data[16:18] in (b"\x02\0", b"\x03\0") and data[18:20] == b"\x3e\0")


def squashfs_offset(path):
    # Match AppImage type2-runtime's read_elf64 without executing --appimage-offset.
    with path.open("rb") as image:
        header = image.read(64)
        require(x86_64_elf(header) and header[8:11] == b"AI\x02",
                "Expected a type 2 x86_64 AppImage")
        shoff, = struct.unpack_from("<Q", header, 40)
        entsize, count = struct.unpack_from("<HH", header, 58)
        table_end = shoff + count * entsize
        size = path.stat().st_size
        require(shoff >= 64 and entsize == 64 and count > 0 and table_end < size,
                "Invalid AppImage section table")
        image.seek(table_end - entsize + 24)
        start, length = struct.unpack("<QQ", image.read(16))
        offset = max(table_end, start + length)
        require(offset < size, "Invalid AppImage offset")
        image.seek(offset)
        require(image.read(4) == b"hsqs", "Expected an embedded SquashFS filesystem")
        return offset


def check_appimage_program(program, version, keys, *, local_fixture=False):
    marker = b"ThousandPonds-AppImage-v1:" + version.encode("ascii") + b"\0"
    require(x86_64_elf(program) and APP_ID.encode() in program and marker in program,
            "Expected the ThousandPonds x86_64 Linux application at the requested version")
    # Tauri replaces its unknown bundle token at packaging time. This is a
    # sanity check for a missed bundling step, not proof of build provenance.
    require(b"__TAURI_BUNDLE_TYPE_VAR_APP" in program and b"__TAURI_BUNDLE_TYPE_VAR_UNK" not in program,
            "Expected a desktop binary packaged by the Tauri AppImage bundler")
    check_updater(program, keys, b"ThousandPonds-Fixture-HTTPS", local_fixture)


def check_appimage(path, version, keys, *, local_fixture=False):
    offset = squashfs_offset(path)
    config = ROOT / "desktop/src-tauri"
    app = json.loads((config / "tauri.conf.json").read_bytes())
    linux = json.loads((config / "tauri.linux.conf.json").read_bytes())
    updater = linux["plugins"]["updater"]
    require(app["identifier"] == APP_ID and app["productName"] == PRODUCT
            and linux["bundle"]["targets"] == ["appimage"]
            and updater["requireSignedVersion"] is True and updater["allowDowngrades"] is False,
            "Expected the AppImage configuration with signed versions and downgrades disabled")
    tool = shutil.which("unsquashfs")
    require(tool and Path(tool).is_absolute(), "Install squashfs-tools to inspect the AppImage")
    extract = [tool, "-cat", "-no-wildcards", "-offset", str(offset), path]
    program = read_member([*extract, "usr/bin/thousandponds"], MAX_APPIMAGE)
    check_appimage_program(program, version, keys, local_fixture=local_fixture)
    check_codex(extract, windows=False)


# The pinned Tauri CLI signs only. Use Node's built-in Ed25519 verifier with
# the Minisign ED prehash and global signature, without forwarding secrets.
VERIFY = """
const crypto = require('node:crypto');
const [pub, digest, sig, comment, globalSig] = JSON.parse(require('node:fs').readFileSync(0, 'utf8'))
    .map(data => Buffer.from(data, 'base64'));
const key = crypto.createPublicKey({key: {kty:'OKP', crv:'Ed25519', x:pub.toString('base64url')}, format:'jwk'});
if (!crypto.verify(null, digest, key, sig) ||
    !crypto.verify(null, Buffer.concat([sig, comment]), key, globalSig)) process.exit(1);
"""


def verify_signature(path, version, pub, signature):
    require(CLI.is_file(), "Install the pinned desktop dependencies first")
    verify_detached(path, version, pub, signature)


def verify_detached(path, version, pub, signature):
    """Offline verification uses only the system Node runtime and its crypto module."""
    lines = decode(signature).decode("ascii").splitlines()
    require(len(lines) == 4 and lines[0].startswith("untrusted comment: ")
            and lines[2].startswith("trusted comment: "), "Malformed Tauri signature")
    signed, comment, global_sig = decode(lines[1]), lines[2][17:], decode(lines[3])
    require(re.fullmatch(r"timestamp:[0-9]+\tfile:" + re.escape(path.name)
                         + r"\tversion:" + re.escape(version), comment),
            "Tauri signature is missing the expected version or filename")
    key = public_key(pub)
    require(len(signed) == 74 and signed[:2] == b"ED" and signed[2:10] == key[2:10]
            and len(global_sig) == 64, "Signing key does not match the selected channel")
    with path.open("rb") as data:
        digest = hashlib.file_digest(data, "blake2b").digest()
    message = [b64(x) for x in (key[10:], digest, signed[10:], comment.encode(), global_sig)]
    result = subprocess.run([node_runtime(), "-e", VERIFY], env=tool_env(), input=json.dumps(message).encode(),
                            capture_output=True, timeout=30)
    require(result.returncode == 0, "Signature verification failed")


def sign(path, version, pub):
    # Never place credentials in arguments or display a signing tool's logs.
    secret = os.environ.get(KEY, "").strip()
    password = os.environ.get(PASSWORD, "")
    require(secret and password.strip() and not os.environ.get(KEY + "_PATH"),
            "An encrypted signing key and password must be supplied via the signing environment")
    lines = decode(secret).decode("ascii").splitlines()
    require(len(lines) == 2 and lines[0].startswith("untrusted comment: ")
            and decode(lines[1]).startswith(b"EdScB2"), "Expected a Tauri encrypted signing key")
    env = {**tool_env(), KEY: secret, PASSWORD: password}
    result = subprocess.run([node(), CLI, "signer", "sign", "--app-version", version, path],
                            env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120)
    require(result.returncode == 0, "Tauri signing failed")
    signature = read_file(Path(str(path) + ".sig"), 4096).decode("ascii").strip()
    verify_signature(path, version, pub, signature)
    return signature


def encode(obj):
    return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def build_files(folder, installer, version, channel, notes, pub, *, appimage=False):
    target = "linux-x86_64-appimage" if appimage else "windows-x86_64-nsis"
    manifest = "linux-x86_64.json" if appimage else "windows-x86_64.json"
    signature = sign(installer, version, pub)
    with installer.open("rb") as data:
        digest = hashlib.file_digest(data, "sha256").hexdigest()
    asset = {
        "url": f"{DOWNLOAD}/v{version}/{installer.name}",
        "size": installer.stat().st_size,
        "sha256": digest,
        "signature": signature,
    }
    payload = encode({"version": version, "channel": channel, "notes": notes,
                      "platforms": {target: asset}})
    raw = folder.parent / "payload.json"
    raw.write_bytes(payload)
    envelope = {"manifest": b64(payload), "signature": sign(raw, version, pub)}
    (folder / manifest).write_bytes(encode(envelope))
    (folder / "RELEASE_NOTES.md").write_bytes(notes.encode("utf-8"))


def finish_linux(folder, output):
    # A plain POSIX rename can silently replace an empty directory created during signing.
    rename = getattr(ctypes.CDLL(None), "renameat2", None)
    at_fdcwd, noreplace = -100, 1
    require(rename and rename(at_fdcwd, os.fsencode(folder), at_fdcwd, os.fsencode(output), noreplace) == 0,
            "Cannot finalize the output directory without overwriting")


def prepare(installer, output, version, channel, notes, *, local_fixture=False):
    require(sys.platform in ("win32", "linux"), "Signing requires Windows or Linux")
    appimage = sys.platform == "linux"
    suffix = "_amd64.AppImage" if appimage else "_x64-setup.exe"
    require(installer.name == f"{PRODUCT}_{version}{suffix}", "Unexpected installer name, version or platform")
    require(not output.exists() and not output.is_symlink() and output.parent.is_dir(),
            "Choose a fresh output directory under an existing parent")
    keys = configured_keys()
    info = subprocess.run([node(), CLI, "--version"], capture_output=True, env=tool_env(), timeout=30)
    require(info.returncode == 0 and info.stdout.strip() == b"tauri-cli 2.13.1",
            "Expected the pinned Tauri CLI 2.13.1")
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        folder = Path(work) / "result"
        folder.mkdir()
        target = folder / f"ThousandPonds_{version}{suffix}"
        target.write_bytes(read_file(installer, MAX_APPIMAGE if appimage else MAX_INSTALLER))
        check = check_appimage if appimage else check_installer
        check(target, version, keys, local_fixture=local_fixture)
        build_files(folder, target, version, channel, notes, keys[channel], appimage=appimage)
        if appimage:
            finish_linux(folder, output)
        else:
            # Windows rename refuses to replace an output that appeared during signing.
            folder.rename(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--version", required=True)
    parser.add_argument("--channel", required=True, choices=CHANNELS)
    parser.add_argument("--installer", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--check-notes", action="store_true")
    args = parser.parse_args()
    if args.check_notes and (args.installer or args.output):
        parser.error("--check-notes cannot be combined with signing options")
    if not args.check_notes and not (args.installer and args.output):
        parser.error("specify --installer and --output to sign, or --check-notes to validate only")
    try:
        notes = read_notes(args.version, args.channel)
        if not args.check_notes:
            prepare(args.installer, args.output.absolute(), args.version, args.channel, notes)
    except Invalid as error:
        parser.error(str(error))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        parser.error("Release preparation failed. Check the files, key encoding and installed tools.")
    print("Release notes checked." if args.check_notes else "Signed files verified locally. Nothing published.")


if __name__ == "__main__":
    main()
