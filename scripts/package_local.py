"""Build and smoke-test the native executor and browser service in a fresh local directory."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROGRAMS = ("thousandponds-executor", "thousandponds-web")
spec = importlib.util.spec_from_file_location("codex", ROOT / "scripts/prepare_codex.py")
codex = importlib.util.module_from_spec(spec)
spec.loader.exec_module(codex)


def build():
    # The web binary embeds this build of the frontend. No Vite server or
    # checkout-relative paths should be needed in the finished package.
    npm = "npm.cmd" if os.name == "nt" else "npm"
    subprocess.run([npm, "run", "build"], cwd=ROOT / "desktop", check=True)
    output = subprocess.check_output([
        "cargo", "build", "--release", "--locked", "-p", "thousandponds-local",
        "--bins", "--message-format=json-render-diagnostics",
    ], cwd=ROOT)
    # Use Cargo's own artifact paths, including when CARGO_TARGET_DIR is set.
    programs = {}
    for line in output.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-artifact" and message.get("executable"):
            programs[message["target"]["name"]] = Path(message["executable"])
    if programs.keys() != set(PROGRAMS):
        raise ValueError("Expected only the two local application binaries")
    return programs


def package(destination):
    if os.path.lexists(destination):
        raise ValueError("Output already exists. Choose a new directory with --output")
    platform = codex.target()
    codex.prepare(codex.DEST, platform)
    programs = build()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temporary:
        work = Path(temporary)
        stage = work / "local"
        stage.mkdir(mode=0o700)
        for name, program in programs.items():
            filename = name + (".exe" if os.name == "nt" else "")
            if program.name != filename or program.is_symlink() or not program.is_file():
                raise ValueError(f"Expected a native executable for {name}")
            shutil.copy2(program, stage / filename)
        resources = stage / "codex-agent"
        shutil.copytree(codex.DEST, resources, symlinks=True)
        agent = codex.prepare(resources, platform, check=True)
        # Run outside the package and checkout, without using the user's Codex profile.
        home = work / "codex-home"
        home.mkdir(mode=0o700)
        version = subprocess.check_output(
            [agent, "--version"], env={**os.environ, "CODEX_HOME": str(home)},
            cwd=work, stdin=subprocess.DEVNULL, timeout=20,
        )
        if version.split()[-1:] != [codex.PINS["version"].encode("ascii")]:
            raise ValueError("Unexpected bundled Codex version")
        for program in programs.values():
            help_text = subprocess.check_output(
                [stage / program.name, "--help"], cwd=work, stdin=subprocess.DEVNULL, timeout=20,
            )
            build_id = os.environ.get("THOUSANDPONDS_LOCAL_BUILD", "development")
            role = program.stem.removeprefix("thousandponds-")
            version_text = subprocess.check_output(
                [stage / program.name, "--version"], cwd=work, stdin=subprocess.DEVNULL, timeout=20,
            )
            if version_text.strip() != f"ThousandPonds-Local/{build_id}/{role}".encode("ascii"):
                raise ValueError(f"Unexpected build identity for {program.name}")
            if b"--data-dir" not in help_text:
                raise ValueError(f"Missing local startup instructions for {program.name}")
        stage.rename(destination)
    print(f"Verified the executor, web service and Codex {codex.PINS['version']} in {destination}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--output", type=Path, default=ROOT / "target/local",
                        help="New package directory (default: target/local)")
    args = parser.parse_args()
    try:
        package(args.output.absolute())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))
