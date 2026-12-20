"""Publish one reviewed preview and then advance the existing two-platform update feed."""
from contextlib import closing
from http.client import HTTPSConnection
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tempfile
import time
import zipfile

spec = importlib.util.spec_from_file_location("source", Path(__file__).with_name("preview_source.py"))
source = importlib.util.module_from_spec(spec)
spec.loader.exec_module(source)
gate, sign = source.gate, source.sign
require, release = gate.require, sign.release
verify_public = sign.load("preview_download").verify_public
CHANNEL = "update-preview"
MANIFESTS = [p[0] + ".json" for p in sign.common.PLATFORMS.values()]
RELEASES = f"https://github.com/{gate.REPOSITORY}/releases/tag/"


def unpack(archive, folder, info):
    """Check the archive before opening it. Never extract paths, modes or links from ZIP."""
    require(archive.is_file() and not archive.is_symlink() and archive.stat().st_size <= source.MAX_ARCHIVE
            and "sha256:" + sign.sha(archive) == info["artifact_digest"], "Signed archive digest mismatch.")
    expected = sign.limits(info["version"])
    folder.mkdir()
    with zipfile.ZipFile(archive) as bundle:
        for entry in bundle.infolist():
            name = entry.orig_filename
            require(name in expected and 0 < entry.file_size <= expected.pop(name)
                    and stat.S_IFMT(entry.external_attr >> 16) in (0, stat.S_IFREG),
                    "Unexpected ZIP entry, file type or size.")
            with bundle.open(entry) as incoming, (folder / name).open("xb") as out:
                shutil.copyfileobj(incoming, out)
    require(not expected, "Incomplete preview archive.")


def write(path, method="PATCH", *, upload=None, **fields):
    """Confine authenticated writes to Releases. Never follow redirects or log response bodies."""
    host = "uploads.github.com" if upload else "api.github.com"
    headers = {"Authorization": "Bearer " + os.environ["GH_TOKEN"], "User-Agent": "ThousandPonds-publisher",
               "X-GitHub-Api-Version": "2022-11-28", "Accept": "application/vnd.github+json"}
    url = f"/repos/{gate.REPOSITORY}/releases{path}"
    with closing(HTTPSConnection(host, timeout=180 if upload else 30)) as conn:
        if upload:
            headers["Content-Type"] = "application/json" if upload.suffix == ".json" else "application/octet-stream"
            headers["Content-Length"] = str(upload.stat().st_size)
            with upload.open("rb") as stream:
                conn.request(method, url, stream, headers)
        else:
            headers["Content-Type"] = "application/json"
            conn.request(method, url, release.encode(fields) if fields else None, headers)
        with conn.getresponse() as response:
            require(response.status == {"POST": 201, "PATCH": 200, "DELETE": 204}[method],
                    f"GitHub Releases {method} failed (HTTP {response.status}).")
            if method != "DELETE":
                return json.loads(response.read(gate.MAX_RESPONSE))


def fingerprint(asset):
    require(asset["state"] == "uploaded" and gate.positive_id(asset["size"])
            and re.fullmatch("sha256:[0-9a-f]{64}", asset["digest"] or ""), "Unverified release asset.")
    return asset["size"], asset["digest"]


def assets(record):
    # A client checking for updates can change download_count during publication.
    items = {a["name"]: {k: a[k] for k in ("id", "state", "size", "digest")} for a in record["assets"]}
    require(gate.positive_id(record["id"]) and all(gate.positive_id(a["id"]) for a in items.values())
            and len({a["id"] for a in items.values()}) == len(items) == len(record["assets"]),
            "Ambiguous release or asset IDs.")
    return items


def upload(release_id, name, path, expected):
    item = write(f"/{release_id}/assets?name={name}", "POST", upload=path)
    for delay in (1, 2, 4, 8):
        if item.get("digest"):
            break
        require(gate.positive_id(item["id"]), "Invalid uploaded asset ID.")
        time.sleep(delay)
        item = gate.get(f"/releases/assets/{item['id']}")
    require(item["name"] == name and fingerprint(item) == expected, "Upload mismatch.")


def current_main(sha):
    require(gate.get("/git/ref/heads/main")["object"]["sha"] == sha, "Main changed during publication.")


def version_number(version):
    match = release.VERSION.fullmatch(version)
    require(match and match[4] and all(int(n) <= 65535 for n in match.groups()), "Invalid preview version.")
    return tuple(map(int, match.groups()))


def find_version(tag):
    # A tag lookup alone can miss an unfinished draft. Include drafts when looking for conflicts.
    matches = []
    page = 1
    while True:
        batch = gate.get(f"/releases?per_page=20&page={page}")
        matches.extend(r for r in batch if r["tag_name"] == tag)
        if len(batch) < 20:
            break
        page += 1
    require(len(matches) <= 1, "Conflicting preview releases.")
    return matches[0] if matches else None


def published_version(tag):
    # The new release and ref may take a few seconds to become visible. Retry reads only.
    for delay in (1, 2, 4, 8):
        try:
            return gate.get("/releases/tags/" + tag), gate.get("/git/ref/tags/" + tag)
        except (gate.Refused, OSError):
            time.sleep(delay)
    return gate.get("/releases/tags/" + tag), gate.get("/git/ref/tags/" + tag)


def publish_version(folder, version, sha, expected):
    tag = "v" + version
    title = f"{release.PRODUCT} {version}"
    notes = release.read_notes(version, "preview")

    def inspect(record):
        require(record["tag_name"] == tag and record["prerelease"] is True
                and record["target_commitish"] == sha and record["name"] == title
                and record["body"].replace("\r\n", "\n").strip() == notes.strip(),
                "Conflicting preview release or draft.")
        items = assets(record)
        require(all(n in expected and fingerprint(a) == expected[n] for n, a in items.items()),
                "Conflicting release assets. Existing files will not be overwritten.")
        return expected.keys() - items.keys()

    record = find_version(tag)
    refs = [r for r in gate.get("/git/matching-refs/tags/" + tag) if r["ref"] == "refs/tags/" + tag]
    require(not refs or (record and len(refs) == 1 and refs[0]["object"]["sha"] == sha),
            "The release tag already exists or points elsewhere.")
    current_main(sha)
    if record is None:
        record = write("", "POST", tag_name=tag, target_commitish=sha, name=title, body=notes,
                       draft=True, prerelease=True, make_latest="false")
        require(record["draft"] is True, "Expected a draft.")
    missing = inspect(record)
    route = f"/{record['id']}"
    if record["draft"]:
        for name in sorted(missing):
            upload(record["id"], name, folder / name, expected[name])
        draft = gate.get("/releases" + route)
        require(draft["draft"] is True and not inspect(draft), "Incomplete preview draft.")
        current_main(sha)
        write(route, draft=False, prerelease=True, make_latest="false")
    published, ref = published_version(tag)
    require(published["draft"] is False and published["id"] == record["id"] and not inspect(published)
            and ref["object"]["sha"] == sha, "Published preview mismatch.")
    print("Checking public downloads for", RELEASES + tag, flush=True)
    for name in sorted(expected):
        verify_public(tag, folder / name, sign)
    require(gate.get("/git/ref/tags/" + tag)["object"]["sha"] == sha, "Preview tag moved.")


def description(version):
    return f"千潭阁预览版更新清单。下载安装包请前往 [千潭阁 {version}]({RELEASES}v{version})。"


def rename(asset, name):
    changed = write(f"/assets/{asset['id']}", name=name)
    require(changed["id"] == asset["id"] and changed["name"] == name, "Asset rename failed.")


class Channel:
    """The carrier body identifies the committed version. Keep old IDs until both URLs work."""

    def __init__(self, version, expected):
        self.version = version
        self.new = {name: expected[name] for name in MANIFESTS}
        carrier = gate.get(gate.CARRIER)
        require(carrier, "The existing preview channel is missing.")
        self.id = carrier["id"]
        items = assets(carrier)
        match = re.search(r"/releases/tag/v([0-9.]+-preview\.[0-9]+)\)。$", carrier["body"].strip())
        require(match, "Unknown preview channel description.")
        self.previous = match[1]
        # A prior run may have committed the new body but stopped before backup cleanup.
        if self.previous == version:
            for name in items:
                if name.startswith("previous-"):
                    self.previous = name.removeprefix("previous-").rsplit("-for-", 1)[0]
                    break
        require(version_number(self.previous) <= version_number(version), "Refusing to downgrade preview.")
        self.old = {}
        if self.previous != version:
            tag = "v" + self.previous
            prior = gate.get("/releases/tags/" + tag)
            require(prior["tag_name"] == tag and prior["draft"] is False and prior["prerelease"] is True,
                    "Missing previous public preview.")
            before = assets(prior)
            self.old = {n: fingerprint(before[n]) for n in MANIFESTS}
        self.initial = self.inspect(carrier)

    def staged(self, name):
        return f"staged-{self.version}-{name}"

    def backup(self, name):
        return f"previous-{self.previous}-for-{self.version}-{name}"

    def inspect(self, carrier=None):
        carrier = carrier or gate.get(gate.CARRIER)
        require(carrier and carrier["id"] == self.id and carrier["tag_name"] == CHANNEL
                and carrier["name"] == "千潭阁预览版更新清单" and carrier["prerelease"] is True
                and carrier["draft"] is False and carrier.get("immutable") is False,
                "Expected the same mutable preview channel.")
        body = carrier["body"].strip()
        committed = body == description(self.version)
        require(committed or body == description(self.previous), "Unexpected channel description.")
        files = assets(carrier)
        allowed = set(MANIFESTS)
        for n in MANIFESTS:
            staged, backup = self.staged(n), self.backup(n)
            allowed.update([staged, backup])
            if staged in files:
                require(not committed and fingerprint(files[staged]) == self.new[n], "Unexpected staged manifest.")
            if backup in files:
                require(n in self.old and fingerprint(files[backup]) == self.old[n], "Invalid channel backup.")
            if not committed and backup not in files:
                require(n in files and fingerprint(files[n]) == self.old[n], "Changed channel manifest.")
            elif n in files:
                require(staged not in files and fingerprint(files[n]) == self.new[n],
                        "Unexpected replacement manifest.")
            else:
                require(not committed, "Missing live manifest.")
        require(files.keys() <= allowed, "Unrecognized preview channel assets.")
        return committed, files

    def restore(self):
        # Inspect the actual server state even after a timed-out rename or metadata update.
        for n in MANIFESTS:
            for attempt in range(3):
                try:
                    committed, items = self.inspect()
                    if committed:
                        return
                    if self.backup(n) in items:
                        if n in items:
                            rename(items[n], self.staged(n))
                        rename(items[self.backup(n)], n)
                    break
                except Exception:
                    time.sleep(attempt + 1)
        committed, items = self.inspect()
        require(not committed and all(self.backup(n) not in items for n in MANIFESTS),
                "Incomplete recovery. Check the preview channel and its backups.")
        for n in MANIFESTS:
            if self.staged(n) in items:
                write(f"/assets/{items[self.staged(n)]['id']}", "DELETE")

    def switch(self, folder, sha):
        committed, items = self.inspect()
        require((committed, items) == self.initial, "Channel changed during release.")
        current_main(sha)
        if not committed:
            try:
                # Resume after interruption, including between the two renames for a platform.
                for n in MANIFESTS:
                    switched = n in items and self.backup(n) in items
                    if not switched and self.staged(n) not in items:
                        upload(self.id, self.staged(n), folder / n, self.new[n])
                done, staged = self.inspect()
                require(not done and all(staged.get(k) == a for k, a in items.items()), "Concurrent channel edit.")
                current_main(sha)
                for n in MANIFESTS:
                    if self.backup(n) not in staged:
                        rename(staged[n], self.backup(n))
                    if self.staged(n) in staged:
                        rename(staged[self.staged(n)], n)
                done, active = self.inspect()
                require(not done and all(fingerprint(active[n]) == self.new[n] for n in MANIFESTS),
                        "Incomplete channel switch.")
                for n in MANIFESTS:
                    verify_public(CHANNEL, folder / n, sign)
                current_main(sha)
                write(f"/{self.id}", body=description(self.version), prerelease=True, make_latest="false")
                require(self.inspect()[0], "Channel body was not updated.")
            except Exception:
                self.restore()
                raise
        else:
            for n in MANIFESTS:
                verify_public(CHANNEL, folder / n, sign)
        # If cleanup is interrupted, the next dispatch checks the live bytes again before deleting.
        done, items = self.inspect()
        require(done, "Channel body was not updated.")
        for n in MANIFESTS:
            if self.backup(n) in items:
                write(f"/assets/{items[self.backup(n)]['id']}", "DELETE")
        done, items = self.inspect()
        require(done and set(items) == set(MANIFESTS), "Check remaining preview channel files.")


def publish(work):
    require(not any(k.startswith("TAURI_SIGNING_") for k in os.environ), "Unexpected signing credentials.")
    info = source.resolve()
    require(str(info["artifact_id"]) == os.environ["EXPECTED_ARTIFACT_ID"]
            and info["artifact_digest"] == os.environ["EXPECTED_DIGEST"], "Artifact changed after preflight.")
    version, sha = info["version"], info["source"]
    archive, = (work / "archive").iterdir()
    release.CLI = sign.tool.verified_cli(work / "verify-tool")
    with tempfile.TemporaryDirectory(dir=work) as temp:
        folder = Path(temp) / "ready"
        unpack(archive, folder, info)
        sign.verify(folder, version, sha, info["receipts"])
        print("Verified four packages, both signed desktop manifests, notes, source and checksums.", flush=True)
        expected = {p.name: (p.stat().st_size, "sha256:" + sign.sha(p)) for p in folder.iterdir()}
        channel = Channel(version, expected)
        publish_version(folder, version, sha, expected)
        print("Checking both preview channel manifests.", flush=True)
        channel.switch(folder, sha)
    return version


def main():
    try:
        os.umask(0o077)
        version = publish(Path(os.environ["RUNNER_TEMP"]))
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write(f"[千潭阁 {version}]({RELEASES}v{version}) 已发布。Windows 与 Linux 预览版更新入口均已验证。\n")
    except (gate.Refused, release.Invalid) as error:
        print(error, file=sys.stderr)
        return 1
    except Exception:
        # No HTTP diagnostics, signed redirects, arbitrary asset names or credentials in logs.
        print("Preview publication failed. Check the signed archive, release and channel before retrying.",
              file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
