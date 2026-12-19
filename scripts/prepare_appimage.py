"""Install the project's Linux output plugin in Tauri's target-local tools directory."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
PLUGIN = "linuxdeploy-plugin-appimage-x86_64/linuxdeploy-plugin-appimage.AppImage"
HOOK = "apprun-hooks/linuxdeploy-plugin-gtk.sh"
# Tauri CLI 2.13.1 generates this assignment after copying usr/ from appimage.files.
# Installing a second file there cannot run before, or override, this assignment.
ASSIGNMENT = 'export GTK_IM_MODULE_FILE="$APPDIR//usr/lib/gtk-3.0/3.0.0/immodules.cache"'
SELECTION = f'if [[ ! -v GTK_IM_MODULE_FILE ]]; then\n    {ASSIGNMENT}\nfi'
MODULES = (("fcitx5", "libFcitx5GClient.so.2"), ("ibus", "libibus-1.0.so.5"))


def check_modules(appdir):
    # Host modules can require newer GLib symbols than the bundled libraries.
    # The desktop still chooses the input method and runs the actual engine.
    lib = appdir / "usr/lib"
    gtk = lib / "gtk-3.0/3.0.0"
    cache = (gtk / "immodules.cache").read_text(encoding="utf-8")
    for name, client in MODULES:
        filename = f"im-{name}.so"
        if (f'"{filename}"' not in cache or f'"{name}" ' not in cache
                or not (gtk / "immodules" / filename).is_file() or not (lib / client).is_file()):
            raise ValueError(f"Missing {filename} or {client}. Install fcitx5-frontend-gtk3 and ibus-gtk3.")


def configure_gtk(appdir):
    check_modules(appdir)
    hook = appdir / HOOK
    original = hook.read_text(encoding="utf-8")
    if original.splitlines().count(ASSIGNMENT) != 1 or original.count("GTK_IM_MODULE_FILE") != 1:
        raise ValueError("Unexpected linuxdeploy GTK hook. Review the generated AppRun before packaging.")
    hook.write_text(original.replace(ASSIGNMENT, SELECTION), encoding="utf-8")


def install():
    spec = importlib.util.spec_from_file_location("preview_build", HERE / "preview_build.py")
    build = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(build)
    metadata = subprocess.check_output(["cargo", "metadata", "--format-version=1", "--no-deps", "--locked"],
                                       cwd=build.DESKTOP / "src-tauri")
    tools = Path(json.loads(metadata)["target_directory"]) / ".tauri"
    # Preview builds already downloaded and checked all four assets in an
    # isolated cache. Local Tauri builds use the same pins, never a global shim.
    if "LDAI_RUNTIME_FILE" in os.environ:
        source = Path(os.environ["LDAI_RUNTIME_FILE"]).parent
    else:
        source = tools / "thousandponds" / "tauri"
        if not source.exists():
            build.prepare_tools(source.parent)
    for name, _, size, digest in build.LINUX_TOOLS:
        asset = source / name
        if asset.stat().st_size != size or hashlib.sha256(asset.read_bytes()).hexdigest() != digest:
            raise ValueError(f"Incorrect pinned AppImage tool: {name}")
        dest = tools / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        # Replace only the target-local copy. Never write through an existing
        # link or leave the launcher half-written if the build is interrupted.
        with tempfile.TemporaryDirectory(dir=dest.parent) as stage:
            tmp = Path(stage) / dest.name
            if name == PLUGIN:
                command = shlex.join([sys.executable, "-IB", str(Path(__file__).resolve()), str(source)])
                tmp.write_text(f'#!/bin/sh\nexec {command} "$@"\n', encoding="utf-8")
            else:
                shutil.copyfile(asset, tmp)
            tmp.chmod(0o700)
            tmp.replace(dest)


def output(source, args):
    # Forward linuxdeploy's discovery queries unchanged. Intervene only when
    # the AppDir is complete, before the pinned plugin creates the SquashFS.
    if len(args) == 2 and args[0] == "--appdir":
        configure_gtk(Path(args[1]))
    elif args not in (["--plugin-api-version"], ["--plugin-type"]):
        raise ValueError("Unexpected linuxdeploy output plugin arguments")
    os.environ["LDAI_RUNTIME_FILE"] = str(source / "runtime-x86_64")
    os.execv(source / PLUGIN, [str(source / PLUGIN), *args])


if __name__ == "__main__":
    if len(sys.argv) == 1:
        install()
    else:
        output(Path(sys.argv[1]), sys.argv[2:])
