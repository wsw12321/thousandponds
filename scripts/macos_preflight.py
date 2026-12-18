#!/usr/bin/env python3
"""Local macOS release preflight. Never launch the app or an AI CLI."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
COMMAND = ROOT / "crates/runtime/src/cli/command.rs"
APP_CONFIG = ROOT / "desktop/src-tauri/tauri.conf.json"
ARCH = {"arm64": "aarch64", "x86_64": "x86_64"}
TOOLS = {"codex": "@openai/codex", "claude": "@anthropic-ai/claude-code", "opencode": "@opencode/cli"}
MANAGED = {
    "claude": ("/etc/claude-code", "/Library/Application Support/ClaudeCode",
               "/Library/Managed Preferences/com.anthropic.claudecode.plist"),
    "opencode": ("/etc/opencode", "/Library/Application Support/opencode"),
}


def release_rule(name, arch):
    # Reuse the reviewed Rust allowlist. Fail closed if its format or uniqueness changes.
    source = COMMAND.read_text(encoding="utf-8")
    variant = name.capitalize()
    version, = re.findall(r'Backend::' + variant + r'\s*=>\s*"(\d+\.\d+\.\d+)"', source)
    identity, = re.findall(r'Backend::' + variant + r'\s*=>\s*\("([\w.-]+)",\s*"([A-Z0-9]{10})"\)', source)
    digest, = re.findall(r'\("macos",\s*"' + ARCH[arch] + r'",\s*' + variant
                         + r'\)\s*=>\s*\{\s*"([0-9a-f]{64})"\s*\}', source)
    return version, identity, digest


def candidates(name, arch):
    # Terminal PATH can differ from Finder. Skip launchers and look for the actual native npm package.
    bins = [Path("/usr/local/bin"), Path("/opt/homebrew/bin"), Path("/usr/bin"), Path.home() / ".local/bin"]
    if name == "opencode":
        bins.append(Path.home() / ".opencode/bin")
    bins.extend(p for p in map(Path, os.get_exec_path()) if p.is_absolute())
    package = {
        "codex": "vendor/" + ARCH[arch] + "-apple-darwin/bin/codex",
        "claude": "claude", "opencode": "bin/opencode",
    }[name]
    native = TOOLS[name] + "-darwin-" + ("x64" if arch == "x86_64" else arch) + "/" + package
    for folder in dict.fromkeys(bins):
        yield folder / name
    for folder in dict.fromkeys(bins):
        base = folder.parent if folder.name == ".bin" else folder.parent / "lib/node_modules"
        yield base / native
        yield base / TOOLS[name] / "node_modules" / native


def matches(path, expected):
    info = path.stat()
    if (not stat.S_ISREG(info.st_mode) or not os.access(path, os.X_OK)
            or info.st_mode & 0o6002 or info.st_size > 1024 ** 3):
        return False
    sha = hashlib.sha256()
    with path.open("rb") as binary:
        for chunk in iter(lambda: binary.read(1024 ** 2), b""):
            sha.update(chunk)
    return sha.hexdigest() == expected


def signature(run, path, identity, team, bundle=False):
    rule = f'=anchor apple generic and identifier "{identity}" and certificate leaf[subject.OU] = "{team}"'
    flags = ["--deep"] if bundle else []
    run("/usr/bin/codesign", "--verify", "--strict", *flags, "-R", rule, str(path))


def check_cli(run, name, arch, rule):
    _, identity, digest = rule
    for location in MANAGED.get(name, ()):
        try:
            Path(location).lstat()
        except FileNotFoundError:
            continue
        raise ValueError("managed configuration")
    for path in candidates(name, arch):
        try:
            path = path.resolve(strict=True)
            if matches(path, digest):
                signature(run, path, *identity)
                return "摘要与签名一致"
        except (OSError, RuntimeError, subprocess.SubprocessError):
            continue
    raise ValueError("no matching native package")


def check_app(run, path, arch, team):
    bundle = path.resolve(strict=True)
    if bundle.suffix != ".app" or not bundle.is_dir():
        raise ValueError("expected .app")
    cfg = json.loads(APP_CONFIG.read_text(encoding="utf-8"))
    with (bundle / "Contents/Info.plist").open("rb") as fp:
        info = plistlib.load(fp)
    if (info.get("CFBundleIdentifier") != cfg["identifier"]
            or info.get("CFBundleShortVersionString") != cfg["version"]
            or info.get("CFBundleExecutable") != "thousandponds"
            or info.get("CFBundlePackageType") != "APPL"):
        raise ValueError("unexpected bundle")
    exe = bundle / "Contents/MacOS/thousandponds"
    if exe.is_symlink() or not exe.is_file() or not os.access(exe, os.X_OK):
        raise ValueError("invalid executable")
    if arch not in run("/usr/bin/lipo", "-archs", str(exe)).split():
        raise ValueError("wrong architecture")
    signature(run, bundle, cfg["identifier"], team, bundle=True)
    return cfg["version"] + "，包标识、架构与指定团队签名一致"


def inspect(run, arch, app, team):
    failures = []

    def check(label, probe, hint):
        try:
            value = probe()
            if not value:
                raise ValueError("missing")
            print(f"[通过] {label}  {value}")
            return True
        except (OSError, ValueError, KeyError, AttributeError, subprocess.SubprocessError, plistlib.InvalidFileException):
            failures.append(label)
            print(f"[阻塞] {label}  {hint}")
            return False

    def node():
        version = run("node", "--version")
        major, minor, _ = map(int, version.removeprefix("v").split("."))
        if not (major >= 24 or major == 22 and minor >= 12):
            raise ValueError("unsupported Node")
        return version

    def rust():
        output = run("rustc", "-vV")
        host = ARCH[arch] + "-apple-darwin"
        # Minimum declared by tauri 2.13.1 and tauri-build 2.8.1 in the desktop lockfile.
        version = re.match(r"rustc (\d+)\.(\d+)\.", output)
        if (not version or tuple(map(int, version.groups())) < (1, 92)
                or "host: " + host not in output.splitlines()):
            raise ValueError("unsupported Rust or host")
        return output.splitlines()[0] + "  " + host

    def sdk():
        root = Path(run("/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-path"))
        if not root.is_absolute() or not (root / "System/Library/Frameworks/Security.framework").is_dir():
            raise ValueError("missing Security framework in SDK")
        return run("/usr/bin/xcrun", "--sdk", "macosx", "--show-sdk-version")

    check("macOS", lambda: run("/usr/bin/sw_vers", "-productVersion"), "系统版本未知")
    check("Node", node, "需要 Node 22.12+（22 系列）或 24 及以上")
    check("npm", lambda: run("npm", "--version"), "检查 npm")
    check("Rust", rust, "需要 rustc 1.92+ 和匹配的原生目标架构")
    check("Cargo", lambda: run("cargo", "--version"), "检查 Cargo")
    if not check("Xcode", lambda: run("/usr/bin/xcode-select", "-p") and "已选择开发目录",
                 "请先配置本机工具链，跳过 SDK、Git、签名与包检查"):
        return 1
    check("macOS SDK 与 Security.framework", sdk, "核对 Xcode SDK，未访问钥匙串")
    check("系统 Git", lambda: run("/usr/bin/git", "--version"), "Codex 需要系统 Git")
    for name in TOOLS:
        try:
            rule = release_rule(name, arch)
        except (OSError, ValueError):
            failures.append(name)
            print(f"[阻塞] {name}  无法唯一识别运行时版本规则，请检查源码")
            continue
        check(f"{name} {rule[0]}", lambda: check_cli(run, name, arch, rule),
              "检查原生版本、权限、签名、受管配置与搜索路径")
    if app:
        check("已有 .app", lambda: check_app(run, app, arch, team), "检查包结构、版本、架构和团队签名")
    else:
        print("[未验] 未提供已有 .app 与预期 Team ID")
    return int(bool(failures))


def main():
    parser = argparse.ArgumentParser(description="本地静态预检，不启动应用或三款 CLI，不签名。")
    parser.add_argument("--app", type=Path, help="已有的已签名 .app")
    parser.add_argument("--team-id", help="从可信发布记录取得的应用签名团队 ID")
    args = parser.parse_args()
    if (args.app is None) != (args.team_id is None) or (
            args.team_id is not None and not re.fullmatch(r"[A-Z0-9]{10}", args.team_id)):
        parser.error("--app 和 10 位 --team-id 必须一起提供")
    arch = platform.machine()
    if sys.platform != "darwin" or arch not in ARCH:
        print("[未验] 请在 arm64 或 x86_64 的 macOS 原生终端运行")
        return 2
    print(f"当前进程架构 {arch}。未检查真实钥匙串、模型、安装、公证或连续待命。")
    with tempfile.TemporaryDirectory() as tmp:
        # Keep package managers away from account configuration, project hooks and update checks.
        env = dict(PATH=os.defpath, HOME=tmp, RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
                   RUSTUP_AUTO_INSTALL="0", CARGO_NET_OFFLINE="true", npm_config_offline="true",
                   npm_config_update_notifier="false", npm_config_globalconfig=tmp + "/empty-npmrc")
        if node := shutil.which("node"):
            env["PATH"] = str(Path(node).absolute().parent) + os.pathsep + os.defpath

        def run(command, *flags):
            executable = shutil.which(command)
            if not executable:
                raise FileNotFoundError(command)
            result = subprocess.run([str(Path(executable).absolute()), *flags], env=env, cwd=tmp,
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                    check=True, timeout=30, text=True)
            return result.stdout.strip()

        if arch == "x86_64":
            try:
                translated = run("/usr/sbin/sysctl", "-in", "sysctl.proc_translated")
            except (OSError, subprocess.SubprocessError):
                translated = "unknown"
            if translated not in ("", "0"):
                print("[未验] 无法确认原生 Intel 环境，请退出 Rosetta 后重试")
                return 2
        return inspect(run, arch, args.app, args.team_id)


if __name__ == "__main__":
    sys.exit(main())
