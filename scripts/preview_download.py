"""Check public preview downloads against the files verified by preview_sign."""
from contextlib import closing
from http.client import HTTPSConnection, HTTPException
import re
import time

CDN = "release-assets.githubusercontent.com"
RETRY = (0, 2, 5, 10, 20, 30)


def _limit(tag, name, sign):
    if tag == "update-preview":
        if name in {platform[0] + ".json" for platform in sign.common.PLATFORMS.values()}:
            return 64 * 1024
    elif tag.startswith("v"):
        match = sign.release.VERSION.fullmatch(tag[1:])
        if match and match[4] and all(int(n) <= 65535 for n in match.groups()):
            return sign.limits(tag[1:]).get(name, 0)
    raise ValueError("Unexpected preview tag or asset name")


def _redirect(headers):
    # No URL joining, proxy settings or signed URLs in child processes or errors.
    values = headers.get_all("Location", [])
    if len(values) == 1 and values[0].isascii() and values[0].isprintable():
        match = re.fullmatch(r"https://" + re.escape(CDN) +
                             r'(/github-production-release-asset/1500988729/[A-Za-z0-9-]+(?:\?[^#"\\ ]*)?)',
                             values[0])
        if match:
            return match[1]
    raise RuntimeError("Refused unexpected release redirect")


def _same(response, path, size, deadline):
    if response.headers.get_all("Content-Length") not in (None, [str(size)]):
        return False
    with path.open("rb") as local:
        while time.monotonic() < deadline:
            chunk = response.read1(min(64 * 1024, size + 1))
            if not chunk:
                return size == 0 and not local.read(1)
            if len(chunk) > size or local.read(len(chunk)) != chunk:
                return False
            size -= len(chunk)
    return False


def _attempt(target, path, size, deadline):
    for host in ("github.com", CDN):
        with closing(HTTPSConnection(host, timeout=15)) as conn:
            conn.request("GET", target, headers={"Cache-Control": "no-cache",
                                                 "User-Agent": "ThousandPonds-Updater"})
            with conn.getresponse() as response:
                if response.status == 200:
                    return _same(response, path, size, deadline)
                if response.status not in (301, 302, 303, 307, 308):
                    return False
                if host == CDN:
                    raise RuntimeError("Refused second release redirect")
                target = _redirect(response.headers)


def verify_public(tag, path, sign):
    """Compare anonymously, allowing for short-lived 404s or a stale channel manifest."""
    limit = _limit(tag, path.name, sign)
    if sign.release.DOWNLOAD != "https://github.com/wsw12321/thousandponds/releases/download":
        raise ValueError("Unexpected release origin")
    target = f"{sign.release.DOWNLOAD}/{tag}/{path.name}".removeprefix("https://github.com")
    if path.is_symlink() or not path.is_file() or not 0 < (size := path.stat().st_size) <= limit:
        raise ValueError("Invalid verified preview file")
    deadline = time.monotonic() + (120 if limit <= 65536 else 300)
    for delay in RETRY:
        if time.monotonic() + delay >= deadline:
            break
        if delay:
            time.sleep(delay)
        try:
            if _attempt(target, path, size, deadline):
                return
        except (OSError, HTTPException, ValueError):
            # HTTP exceptions can contain the signed request target or raw headers.
            pass
    raise RuntimeError("Public preview download did not match the verified file")
