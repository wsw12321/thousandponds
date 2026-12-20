"""The reviewed preview signing policy. Never read keys from user input or the build environment."""
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
spec = importlib.util.spec_from_file_location("release", HERE / "prepare_release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
require = release.require

# A rotation requires an explicit diff for both the key and its channel binding.
# Fingerprints are SHA-256 of the 32-byte Ed25519 public key, without header or ID.
PINS = {
    "stable": ("68346848678E9ACD", "3c0160e735b348fb802a6fa0abd286f296dc299483d3f30995f8ecb1f91ab45f"),
    "preview": ("D17A03605312BC69", "2f2032e3e8c9de7fffc2a257595289e5674e3332aae0bd851e8c85f9810f2d8c"),
}
PLATFORMS = {
    "windows": ("windows-x86_64", "nsis", "_x64-setup.exe", release.MAX_INSTALLER),
    "linux": ("linux-x86_64", "appimage", "_amd64.AppImage", release.MAX_APPIMAGE),
}

# Only PLATFORMS participate in automatic updates. Manual downloads have
# their own fixed formats and limits, but the same receipt and trust root.
MAX_LOCAL = 192 * 1024 * 1024
LOCAL_FORMATS = {"local-windows": ("zip", b"PK\x03\x04"), "local-linux": ("tar.gz", b"\x1f\x8b\x08")}
PACKAGES = {name: values[3] for name, values in PLATFORMS.items()}
PACKAGES.update(dict.fromkeys(LOCAL_FORMATS, MAX_LOCAL))


def local_name(platform, version):
    suffix, _ = LOCAL_FORMATS[platform]
    return f"ThousandPonds-Local_{version}_{platform.removeprefix('local-')}-x86_64.{suffix}"


def strict_json(data):
    def unique(pairs):
        obj = dict(pairs)
        require(len(obj) == len(pairs), "Duplicate JSON key")
        return obj
    return json.loads(data, object_pairs_hook=unique)


def keys():
    values = strict_json(release.read_file(HERE / "preview_keys.json", 1024))
    require(isinstance(values, dict) and values.keys() == PINS.keys(), "Missing channel or extra key")
    identities = set()
    for channel, (kid, fingerprint) in PINS.items():
        value = values[channel]
        require(isinstance(value, str), "Invalid public key type")
        raw = release.public_key(value)
        canonical = f"untrusted comment: minisign public key: {kid}\n{release.b64(raw)}\n"
        require(raw[2:10][::-1].hex().upper() == kid and
                hashlib.sha256(raw[10:]).hexdigest() == fingerprint and
                release.b64(canonical.encode("ascii")) == value, "Public key pin or channel mismatch")
        identities.add(raw[10:])
    require(len(identities) == 2, "The channels must not share a public key")
    return values


def metadata(version, source):
    require(re.fullmatch("[0-9a-f]{40}", source), "Expected an exact commit")
    # Do not let any signing environment or command-line credentials reach git.
    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, env=release.tool_env(),
                                       stderr=subprocess.DEVNULL, timeout=30).strip()
    require(git("rev-parse", "--verify", "HEAD") == source.encode("ascii"), "Checkout mismatch")
    require(not git("status", "--porcelain", "--untracked-files=no"), "Modified tracked files")
    notes = release.read_notes(version, "preview")
    return {
        "source": source, "version": version, "channel": "preview",
        "notes_sha256": hashlib.sha256(notes.encode()).hexdigest(),
        "keys_sha256": hashlib.sha256(release.encode(keys())).hexdigest(),
    }


def receipt(path, platform, version, source):
    require(platform in PACKAGES, "Unknown platform")
    require(path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1 and
            0 < path.stat().st_size <= PACKAGES[platform], "Unexpected package")
    with path.open("rb") as stream:
        header = stream.read(64)
        if platform in LOCAL_FORMATS:
            require(header.startswith(LOCAL_FORMATS[platform][1]), "Expected a local application archive")
        elif platform == "windows":
            require(header.startswith(b"MZ"), "Expected a Windows installer")
        else:
            require(release.x86_64_elf(header) and header[8:11] == b"AI\x02", "Expected an AppImage")
        stream.seek(0)
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return {**metadata(version, source), "platform": platform, "sha256": digest, "size": path.stat().st_size}
