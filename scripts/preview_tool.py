#!/usr/bin/env python3
"""Install the pinned Tauri signer before granting access to any signing secrets."""
import argparse
import base64
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import stat
import sys
import tarfile
import urllib.request


LOCK = Path(__file__).resolve().parents[1] / "desktop/package-lock.json"
VERSION = "2.13.1"
PACKAGE = "@tauri-apps/cli-linux-x64-gnu"
URL = "https://registry.npmjs.org/@tauri-apps/cli-linux-x64-gnu/-/cli-linux-x64-gnu-2.13.1.tgz"
INTEGRITY = "sha512-zwjFjOipdz2X6W9H77yCQGPVPrHy7qQheYKzVXXXoQR39IWsSqylgjgIZ+atq/HOoaEMyn5OxnhggHgjB7NgUg=="
ARCHIVE_SIZE = 10_039_873
MEMBER = "package/cli.linux-x64-gnu.node"
BINARY_SIZE = 21_441_768
BINARY_SHA256 = "6c7867a6700cb48c667b432624beadd3d01f8386110e7d13138416c0219998cd"

# The binding uses the callback interface from @tauri-apps/cli/main.js.
# No npm install, package lifecycle hooks, project JS or package resolution.
WRAPPER = br"""'use strict'
const args = process.argv.slice(2)
const version = args.length === 1 && args[0] === '--version'
const sign = args.length === 5 && args[0] === 'signer' && args[1] === 'sign' &&
  args[2] === '--app-version' && /^\d+\.\d+\.\d+-preview\.[1-9]\d*$/.test(args[3]) &&
  require('node:path').isAbsolute(args[4])
if (process.platform !== 'linux' || process.arch !== 'x64' ||
    !process.versions.node.startsWith('24.') || !(version || sign)) process.exit(1)
require('./tauri.node').run(args, 'tauri', err => { if (err) process.exit(1) })
"""


def require(ok, message):
    if not ok:
        raise ValueError(message)


def _check_lock():
    require(sys.platform == "linux" and os.uname().machine == "x86_64",
            "The preview signer requires Linux x86_64")
    require(LOCK.is_file() and not LOCK.is_symlink(), "Missing desktop dependency lock")
    lock = json.loads(LOCK.read_bytes())
    try:
        packages = lock["packages"]
        cli = packages["node_modules/@tauri-apps/cli"]
        native = packages["node_modules/" + PACKAGE]
        require(lock["lockfileVersion"] == 3 and
                packages[""]["devDependencies"]["@tauri-apps/cli"] == cli["version"] ==
                cli["optionalDependencies"][PACKAGE] == native["version"] == VERSION and
                native["os"] == ["linux"] and native["cpu"] == ["x64"] and
                native["libc"] == ["glibc"] and native["resolved"] == URL and
                native["integrity"] == INTEGRITY, "Review the changed Tauri CLI dependency")
    except (KeyError, TypeError) as error:
        raise ValueError("Invalid desktop dependency lock") from error


def _check_binary(data):
    require(len(data) == BINARY_SIZE and hashlib.sha256(data).hexdigest() == BINARY_SHA256,
            "Unexpected Tauri signer binary")


def _binary(archive):
    # Authenticate the entire package before allowing the tar parser to see it.
    sri = "sha512-" + base64.b64encode(hashlib.sha512(archive).digest()).decode("ascii")
    require(len(archive) == ARCHIVE_SIZE and sri == INTEGRITY, "Unexpected Tauri package")
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as package:
        members = [m for m in package if m.name == MEMBER]
        require(len(members) == 1 and members[0].isfile() and members[0].size == BINARY_SIZE,
                "Expected exactly one native signer")
        # Do not extract archive paths, executable scripts, symlinks or metadata.
        with package.extractfile(members[0]) as stream:
            data = stream.read(BINARY_SIZE + 1)
    _check_binary(data)
    return data


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        raise ValueError("The pinned Tauri package may not redirect")


def _download():
    # Honor the host's HTTPS proxy, but never consult npm configuration,
    # follow a redirect or let network metadata choose a version or digest.
    opener = urllib.request.build_opener(_NoRedirect())
    with opener.open(URL, timeout=30) as response:
        require(response.status == 200 and response.geturl() == URL, "Tauri package request failed")
        return response.read(ARCHIVE_SIZE + 1)


def verified_cli(directory: Path) -> Path:
    """Recheck the lock, launcher and native library offline without running them."""
    _check_lock()
    directory = directory.absolute()
    info = directory.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077
            and directory.resolve() == directory and
            {path.name for path in directory.iterdir()} == {"cli.cjs", "tauri.node"},
            "Expected a private directory containing only the signer")
    cli, binary = directory / "cli.cjs", directory / "tauri.node"
    for path, size in ((cli, len(WRAPPER)), (binary, BINARY_SIZE)):
        info = path.lstat()
        require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and
                info.st_nlink == 1 and not info.st_mode & 0o022 and info.st_size == size,
                "Expected an unshared regular signer file")
    require(cli.read_bytes() == WRAPPER, "Unexpected signer launcher")
    _check_binary(binary.read_bytes())
    return cli


def install(directory: Path):
    require(not any(name.startswith("TAURI_SIGNING_") for name in os.environ),
            "Install the signer in a step without signing credentials")
    _check_lock()
    require(not directory.exists() and not directory.is_symlink() and directory.parent.is_dir()
            and directory.parent.resolve() == directory.absolute().parent,
            "Choose a fresh signer directory under a trusted existing parent")
    data = _binary(_download())
    directory.mkdir(mode=0o700)
    for name, content in (("tauri.node", data), ("cli.cjs", WRAPPER)):
        with (directory / name).open("xb") as stream:
            os.fchmod(stream.fileno(), 0o400)
            stream.write(content)
    verified_cli(directory)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", choices=["install"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        install(args.directory)
    except (ValueError, OSError, http.client.HTTPException, tarfile.TarError):
        parser.error("Could not install the pinned preview signer")
    print("Verified Tauri CLI 2.13.1 for Node 24 on Linux x86_64.")
