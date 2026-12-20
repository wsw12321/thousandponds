"""Build or independently inspect one native preview package without signing credentials."""
import argparse
import hashlib
from http.client import HTTPException
import importlib.util
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
from urllib.request import urlopen

spec = importlib.util.spec_from_file_location("preview_common", Path(__file__).resolve().with_name("preview_common.py"))
common = importlib.util.module_from_spec(spec)
spec.loader.exec_module(common)
release = common.release
require = release.require
DESKTOP = common.ROOT / "desktop"

# Tauri CLI 2.13.1 linuxdeploy.rs. Both the upstream asset metadata and
# downloaded bytes were checked. A changed "continuous" plugin needs review.
TAURI_TOOLS = "https://github.com/tauri-apps/binary-releases/releases/download/"
LINUX_TOOLS = (
    ("runtime-x86_64", "https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-x86_64",
     944632, "617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46"),
    ("AppRun-x86_64", TAURI_TOOLS + "apprun-old/AppRun-x86_64",
     31552, "f30140a43a0a59e46db21bdefdf749b9e9f2c6946e92afabbacf98b8ae73fb4f"),
    ("linuxdeploy-07333c6-x86_64/linuxdeploy-07333c6-x86_64.AppImage",
     TAURI_TOOLS + "linuxdeploy-07333c6/linuxdeploy-x86_64.AppImage",
     19810808, "36a2d7e274d12e1050d0e9ecfe11d339ed54720b2bec464c286d53f8b07f5c62"),
    ("linuxdeploy-plugin-appimage-x86_64/linuxdeploy-plugin-appimage.AppImage",
     "https://github.com/linuxdeploy/linuxdeploy-plugin-appimage/releases/download/continuous/"
     "linuxdeploy-plugin-appimage-x86_64.AppImage",
     16529912, "31e9f25d8f6169cd27cf443facf36232f95a47dd890b007adcda375cacc1b098"),
)


def prepare_tools(cache):
    require(cache.is_absolute() and not cache.is_symlink(), "Use an isolated absolute XDG_CACHE_HOME")
    tools = cache / "tauri"
    tools.mkdir(mode=0o700, parents=True, exist_ok=False)
    for name, url, size, digest in LINUX_TOOLS:
        path = tools / name
        try:
            with urlopen(url, timeout=90) as response:
                require(response.status == 200 and response.geturl().startswith("https://"),
                        f"Expected an HTTPS release asset for {name}")
                data = response.read(size + 1)
        except (OSError, HTTPException):
            raise release.Invalid(f"Cannot fetch {name}. Check GitHub Releases connectivity and retry.") from None
        require(len(data) == size and hashlib.sha256(data).hexdigest() == digest,
                f"Size or SHA-256 mismatch for {name}. Review the upstream asset before changing the pin.")
        path.parent.mkdir(mode=0o700, exist_ok=True)
        with path.open("xb") as target:
            target.write(data)
        path.chmod(0o700)
        with path.open("rb") as stored:
            require(hashlib.file_digest(stored, "sha256").hexdigest() == digest,
                    f"Cached {name} failed verification")


def check_host(target):
    # Inspect names only. A signing job, alternate trust roots or a test
    # configuration must never enter this build/inspection path.
    require(not any(name.upper().startswith(("TAURI_SIGNING_", "THOUSANDPONDS_", "TAURI_CONFIG",
                                             "CARGO_FEATURE_UPDATER_FIXTURE")) for name in os.environ),
            "Remove signing, fixture and updater overrides before building or inspecting")
    require(sys.platform == {"windows": "win32", "linux": "linux"}[target]
            and sys.maxsize == 2**63 - 1 and platform.machine().lower() in ("x86_64", "amd64"),
            "Use the matching native x86_64 host")


def build_env():
    # Pass only toolchain locations and platform defaults, not runner tokens,
    # GitHub file commands, npm overrides, preload flags or signing variables.
    names = ("CARGO_HOME", "CARGO_TARGET_DIR", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "XDG_CACHE_HOME",
             "LANG", "LC_ALL", "USER", "USERNAME", "SHELL", "SystemDrive", "ComSpec", "PATHEXT",
             "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "NUMBER_OF_PROCESSORS",
             "PROCESSOR_ARCHITECTURE", "HOMEDRIVE", "HOMEPATH")
    return {**release.tool_env(), **{key: os.environ[key] for key in names if key in os.environ}, "CI": "true"}


def compile_package(target, version, work):
    env = build_env()
    out = Path(env.get("CARGO_TARGET_DIR", ""))
    require(out.is_absolute(), "Expected an absolute CARGO_TARGET_DIR")
    _, bundle, suffix, _ = common.PLATFORMS[target]
    directory = out / "release/bundle" / bundle
    require(not os.path.lexists(directory), "Use a clean target directory for each preview")
    triple = "x86_64-pc-windows-msvc" if target == "windows" else "x86_64-unknown-linux-gnu"
    info = subprocess.check_output(["rustc", "-vV"], env=env, timeout=30).splitlines()
    require(f"host: {triple}".encode() in info, "Unexpected Rust host toolchain")
    npm = "npm.cmd" if target == "windows" else "npm"
    subprocess.run([npm, "ci", "--ignore-scripts", "--no-audit", "--no-fund"],
                   cwd=DESKTOP, env=env, check=True)
    if target == "linux":
        prepare_tools(Path(env.get("XDG_CACHE_HOME", "")))
        env["LDAI_RUNTIME_FILE"] = str(Path(env["XDG_CACHE_HOME"]) / "tauri/runtime-x86_64")
    config = work / "version.json"
    config.write_text(json.dumps({"version": version}), encoding="utf-8")
    for channel, value in common.keys().items():
        env[f"THOUSANDPONDS_{channel.upper()}_PUBKEY"] = value
    subprocess.run([release.node(), release.CLI, "build", "--ci", "--config", config,
                    "--bundles", bundle, "--", "--locked"], cwd=DESKTOP, env=env, check=True)
    return directory / f"{release.PRODUCT}_{version}{suffix}"


def single_input(directory, target):
    require(directory.is_absolute() and directory.is_dir() and not directory.is_symlink()
            and not directory.is_junction(), "Expected a real package directory")
    package = directory / f"{target}.bin"
    require([p.name for p in directory.iterdir()] == [package.name], "Expected only the named package")
    return package


def validate(package, target, version, source, work):
    receipt = common.receipt(package, target, version, source)
    # check_installer writes a fixed desktop.exe into path.parent.parent to
    # inspect Windows resources. Keep it entirely inside this private staging area.
    temp = work / "native"
    temp.mkdir()
    path = temp / f"ThousandPonds_{version}{common.PLATFORMS[target][2]}"
    shutil.copyfile(package, path)
    check = release.check_installer if target == "windows" else release.check_appimage
    check(path, version, common.keys())
    require(common.receipt(path, target, version, source) == receipt, "Package changed during inspection")
    return receipt


def local_package(args, work):
    # Local archives are manual downloads. Their programs never receive updater
    # keys or replace the desktop installers in the feed.
    spec = importlib.util.spec_from_file_location("preview_local", common.HERE / "preview_local.py")
    local = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(local)
    target, version, source = args.platform, args.version, args.source
    label = "local-" + target
    if args.command == "build":
        output = args.output
        require(output.is_absolute() and not os.path.lexists(output) and output.parent.is_dir(),
                "Use a new absolute output directory under an existing parent")
        directory = work / "local"
        env = dict(build_env(), THOUSANDPONDS_LOCAL_BUILD=f"{version}/{source}")
        subprocess.run([sys.executable, "-IB", common.HERE / "package_local.py", "--output", directory],
                       cwd=common.ROOT, env=env, check=True)
        output.mkdir(mode=0o700)
        local.pack(directory, output / (label + ".bin"), target, version, source)
    else:
        output = args.input
    archive = single_input(output, label)
    receipt = common.receipt(archive, label, version, source)
    local.inspect(archive, target, version, source)
    require(common.receipt(single_input(output, label), label, version, source) == receipt,
            "Local archive changed during inspection")
    return receipt


def run(args):
    target, version, source = args.platform, args.version, args.source
    check_host(target)
    common.metadata(version, source)
    with tempfile.TemporaryDirectory(prefix="preview-check-") as tmp:
        work = Path(tmp)
        if args.local:
            result = local_package(args, work)
        elif args.command == "inspect":
            package = single_input(args.input, target)
            result = validate(package, target, version, source, work)
            require(common.receipt(single_input(args.input, target), target, version, source) == result,
                    "Inspection input changed")
        else:
            output = args.output
            require(output.is_absolute() and not os.path.lexists(output) and output.parent.is_dir(),
                    "Use a new absolute output directory under an existing parent")
            package = compile_package(target, version, work)
            result = validate(package, target, version, source, work)
            output.mkdir(mode=0o700)
            shutil.copyfile(package, output / f"{target}.bin")
            require(common.receipt(single_input(output, target), target, version, source) == result,
                    "Staged bytes do not match the inspected package")
    record = json.dumps(result, separators=(",", ":"), sort_keys=True, ensure_ascii=True, allow_nan=False)
    print(f"Inspected {result['platform']} {version} from {source}, {result['size']} bytes, SHA-256 {result['sha256']}")
    if "GITHUB_OUTPUT" in os.environ:
        with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8", newline="\n") as outputs:
            outputs.write(f"receipt={record}\n")
    else:
        require(os.environ.get("GITHUB_ACTIONS") != "true", "Missing GitHub step output")
        print(f"receipt={record}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    commands = parser.add_subparsers(dest="command", required=True)
    for command, folder in (("build", "--output"), ("inspect", "--input")):
        p = commands.add_parser(command, allow_abbrev=False)
        p.add_argument("--platform", required=True, choices=("windows", "linux"))
        p.add_argument("--local", action="store_true", help="Use the separate executor and web archive")
        p.add_argument("--version", required=True)
        p.add_argument("--source", required=True)
        p.add_argument(folder, type=Path, required=True)
    try:
        run(parser.parse_args())
    except release.Invalid as error:
        parser.error(str(error))
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        parser.error("Native preview verification failed. Check the toolchain, checkout and package.")


if __name__ == "__main__":
    main()
