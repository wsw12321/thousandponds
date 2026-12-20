"""Bind four independently inspected packages to one preview without executing or unpacking them."""
import argparse
import hashlib
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


common = load("preview_common")
release = common.release
require = release.require
tool = load("preview_tool")


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def exact(directory, names):
    require(not directory.is_symlink() and directory.is_dir()
            and {f.name for f in directory.iterdir()} == set(names), "Unexpected directory contents")


def checked_inputs(root, version, source):
    exact(root, common.PACKAGES)
    receipts = {}
    for platform in common.PACKAGES:
        name = platform + ".bin"
        exact(root / platform, [name])
        item = common.receipt(root / platform / name, platform, version, source)
        approved = common.strict_json(os.environ[platform.upper().replace("-", "_") + "_RECEIPT"])
        require(approved == item, "Source, notes, keys or package differ from the native inspection")
        receipts[platform] = item
    return receipts


def assets(version):
    for platform, (target, kind, suffix, limit) in common.PLATFORMS.items():
        yield platform, target, kind, f"ThousandPonds_{version}{suffix}", limit
    for platform in common.LOCAL_FORMATS:
        # A manual archive has its own detached signature, never an update manifest.
        yield platform, None, None, common.local_name(platform, version), common.PACKAGES[platform]


def limits(version):
    """Exact flat archive layout for a two-platform preview."""
    sizes = {"RELEASE_NOTES.md": release.MAX_NOTES, "SOURCE.json": 4096,
             "SHA256SUMS": 4096, "SHA256SUMS.sig": 4096}
    for _, target, _, filename, limit in assets(version):
        sizes[filename] = limit
        sizes[filename + ".sig"] = 4096
        if target:
            sizes[target + ".json"] = 64 * 1024
    return sizes


def checksums(folder, names):
    return "".join(f"{sha(folder / name)}  {name}\n" for name in sorted(names)).encode("ascii")


def verify(folder, version, source, receipts):
    """Reconstruct and check all externally visible files from trusted input, never execute them."""
    require(list(receipts) == list(common.PACKAGES), "Expected four ordered package receipts")
    sizes = limits(version)
    exact(folder, sizes)
    require(all(not p.is_symlink() and p.is_file() and p.stat().st_nlink == 1
                and 0 < p.stat().st_size <= sizes[p.name] for p in folder.iterdir()),
            "Unexpected staging file type or size")
    notes = release.read_notes(version, "preview")
    pub = common.keys()["preview"]
    require((folder / "RELEASE_NOTES.md").read_bytes() == notes.encode()
            and (folder / "SOURCE.json").read_bytes() == release.encode(receipts),
            "The staged release description changed")
    for platform, target, kind, filename, _ in assets(version):
        package = folder / filename
        receipt = common.receipt(package, platform, version, source)
        require(receipt == receipts[platform], "Package changed after inspection")
        sig = release.read_file(folder / (filename + ".sig"), 4096).decode("ascii").strip()
        release.verify_signature(package, version, pub, sig)
        if platform in common.LOCAL_FORMATS:
            continue
        asset = {
            "url": f"{release.DOWNLOAD}/v{version}/{filename}",
            "size": receipt["size"], "sha256": receipt["sha256"], "signature": sig,
        }
        payload = release.encode({"version": version, "channel": "preview", "notes": notes,
                                  "platforms": {target + "-" + kind: asset}})
        raw = release.read_file(folder / (target + ".json"), 64 * 1024)
        envelope = common.strict_json(raw)
        require(isinstance(envelope, dict) and set(envelope) == {"manifest", "signature"}
                and envelope["manifest"] == release.b64(payload)
                and isinstance(envelope["signature"], str), "Unexpected signed metadata")
        with tempfile.TemporaryDirectory() as work:
            temp = Path(work) / "payload.json"
            temp.write_bytes(payload)
            release.verify_signature(temp, version, pub, envelope["signature"])
    sums = folder / "SHA256SUMS"
    names = sizes.keys() - {"SHA256SUMS", "SHA256SUMS.sig"}
    require(sums.read_bytes() == checksums(folder, names), "Bad checksum list")
    release.verify_signature(sums, version, pub, (folder / "SHA256SUMS.sig").read_text("ascii").strip())


def stage(root, output, version, source, receipts, cli_dir):
    require(not output.exists() and not output.is_symlink() and output.parent.is_dir(),
            "Use a new output directory")
    # The minimal CLI is produced before this job step. No npm resolution, package
    # extraction, install scripts, web requests or code from the build runner.
    release.CLI = tool.verified_cli(cli_dir)
    info = subprocess.run([release.node(), release.CLI, "--version"], capture_output=True,
                          stdin=subprocess.DEVNULL, env=release.tool_env(), timeout=30)
    require(info.returncode == 0 and info.stdout.strip() == b"tauri-cli 2.13.1", "Unexpected signer")
    notes = release.read_notes(version, "preview")
    pub = common.keys()["preview"]
    with tempfile.TemporaryDirectory(dir=output.parent) as work:
        folder = Path(work) / "ready"
        folder.mkdir()
        for platform, _, _, filename, limit in assets(version):
            package = folder / filename
            package.write_bytes(release.read_file(root / platform / (platform + ".bin"), limit))
            require(common.receipt(package, platform, version, source) == receipts[platform],
                    "Input changed before signing")
            if platform in common.LOCAL_FORMATS:
                release.sign(package, version, pub)
                continue
            # build_files creates payload.json and its detached signature in the
            # parent folder. Never reuse a previous signature or export either.
            release.build_files(folder, package, version, "preview", notes, pub, appimage=platform == "linux")
            (folder.parent / "payload.json").unlink()
            (folder.parent / "payload.json.sig").unlink()
        (folder / "SOURCE.json").write_bytes(release.encode(receipts))
        sums = folder / "SHA256SUMS"
        sums.write_bytes(checksums(folder, [p.name for p in folder.iterdir()]))
        release.sign(sums, version, pub)
        verify(folder, version, source, receipts)
        release.finish_linux(folder, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("action", choices=("sign", "verify"))
    parser.add_argument("--version", required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--input", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--tool", type=Path, required=True)
    args = parser.parse_args()
    try:
        os.umask(0o077)
        require(sys.platform == "linux" and os.uname().machine == "x86_64", "Expected x86_64 Linux")
        if os.environ.get("GITHUB_ACTIONS"):
            require(os.environ.get("GITHUB_ACTIONS") == "true"
                    and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
                    and os.environ.get("GITHUB_REPOSITORY_ID") == "1500988729"
                    and os.environ.get("GITHUB_REF") == "refs/heads/main"
                    and os.environ.get("GITHUB_RUN_ATTEMPT") == "1"
                    and os.environ.get("GITHUB_SHA") == args.source
                    and os.environ.get("PREVIEW_APPROVED") == "true", "Expected a protected preview run")
        root, output = args.input.absolute(), args.output.absolute()
        receipts = checked_inputs(root, args.version, args.source)
        if args.action == "sign":
            require(args.tool and os.environ.get(release.KEY) and os.environ.get(release.PASSWORD),
                    "Missing protected preview credentials or signing tool")
            stage(root, output, args.version, args.source, receipts, args.tool)
        else:
            require(not any(k.startswith("TAURI_SIGNING_") for k in os.environ),
                    "Independent verification must not receive credentials")
            # The verifier starts in a fresh Python process with no project npm tree.
            # Re-pin the local CLI path for the shared Node resolver. Verification
            # itself uses Node crypto only and never runs the signing CLI.
            release.CLI = tool.verified_cli(args.tool)
            verify(output, args.version, args.source, receipts)
    except Exception:
        # Never forward errors, input data, CLI output or subprocess diagnostics.
        print("Preview preparation refused. Check the source, approval, receipts, keys and files.", file=sys.stderr)
        return 1
    print("All four preview packages, signed manifests, notes and checksums verified. Nothing published.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
