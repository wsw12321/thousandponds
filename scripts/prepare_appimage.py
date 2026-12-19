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

HERE = Path(__file__).resolve().parent
PLUGIN = "linuxdeploy-plugin-appimage-x86_64/linuxdeploy-plugin-appimage.AppImage"
HOOK = "apprun-hooks/linuxdeploy-plugin-gtk.sh"
# Tauri CLI 2.13.1 generates this assignment after copying usr/ from appimage.files.
# Installing a second file there cannot run before, or override, this assignment.
ASSIGNMENT = 'export GTK_IM_MODULE_FILE="$APPDIR//usr/lib/gtk-3.0/3.0.0/immodules.cache"'
SELECTION = '''if [[ ! -v GTK_IM_MODULE_FILE ]]; then
    export GTK_IM_MODULE_FILE="$APPDIR//usr/lib/gtk-3.0/3.0.0/immodules.cache"
    for _ponds_lib in /usr/lib/x86_64-linux-gnu /usr/lib64 /usr/lib; do
        _ponds_cache="$_ponds_lib/gtk-3.0/3.0.0/immodules.cache"
        if [[ -f "$_ponds_cache" && -r "$_ponds_cache" && -s "$_ponds_cache" ]]; then
            export GTK_IM_MODULE_FILE="$_ponds_cache"
            break
        fi
    done
    unset _ponds_lib _ponds_cache
fi'''


def configure_gtk(appdir):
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
        if name == PLUGIN:
            command = shlex.join([sys.executable, "-IB", str(Path(__file__).resolve()), str(source)])
            dest.write_text(f'#!/bin/sh\nexec {command} "$@"\n', encoding="utf-8")
        else:
            shutil.copyfile(asset, dest)
        dest.chmod(0o700)


def output(source, args):
    # Forward linuxdeploy's discovery queries unchanged. Intervene only when
    # the AppDir is complete, before the pinned plugin creates the SquashFS.
    if "--appdir" in args:
        configure_gtk(Path(args[args.index("--appdir") + 1]))
    os.environ["LDAI_RUNTIME_FILE"] = str(source / "runtime-x86_64")
    os.execv(source / PLUGIN, [str(source / PLUGIN), *args])


if __name__ == "__main__":
    if len(sys.argv) == 1:
        install()
    else:
        output(Path(sys.argv[1]), sys.argv[2:])
