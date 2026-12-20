"""Resolve the signed preview for the current main commit using read-only GitHub calls."""
import importlib.util
import os
from pathlib import Path
import re
import sys


def load(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().with_name(name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sign = load("preview_sign")
gate = load("preview_gate")
require = gate.require
RAW_NAMES = {platform + ".bin" for platform in sign.common.PACKAGES}
# The signed artifact uses compression-level 0. Bound the ZIP overhead, two
# desktop manifests, signatures, notes, checksums and receipts separately.
MAX_ARCHIVE = sum(sign.common.PACKAGES.values()) + 1024 * 1024
OUTPUTS = ("version", "source", "run_id", "artifact_id", "artifact_name", "artifact_digest")


def context():
    env = os.environ
    required = {
        "GITHUB_ACTIONS": "true", "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF_TYPE": "branch", "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": gate.REPOSITORY, "GITHUB_REPOSITORY_ID": str(gate.REPOSITORY_ID),
        "GITHUB_RUN_ATTEMPT": "1",
    }
    require(all(env.get(k) == v for k, v in required.items()),
            "Expected a first manual dispatch on this repository's main branch.")
    source = env.get("GITHUB_SHA", "")
    require(re.fullmatch("[0-9a-f]{40}", source) and source == env.get("GITHUB_WORKFLOW_SHA"),
            "The publishing workflow and source commits must match.")
    run_id = env.get("SIGNING_RUN_ID", "")
    require(re.fullmatch("[1-9][0-9]{0,19}", run_id), "Supply the numeric preview signing run ID.")
    require(re.fullmatch("[!-~]+", env.get("GH_TOKEN", "")), "A GitHub token is required.")
    return source, run_id


def check_signing_run(source, run_id):
    repo = gate.get("")
    require(repo["id"] == gate.REPOSITORY_ID and repo["full_name"] == gate.REPOSITORY
            and repo["visibility"] == "public" and repo["private"] is False,
            "Expected the public ThousandPonds repository.")
    run = gate.get(f"/actions/runs/{run_id}")
    require(gate.positive_id(run["id"]) and run["id"] == int(run_id)
            and all(r["id"] == gate.REPOSITORY_ID and r["full_name"] == gate.REPOSITORY
                    for r in (run["repository"], run["head_repository"]))
            and run["head_branch"] == "main" and run["head_sha"] == source
            and run["path"] == ".github/workflows/preview-sign.yml"
            and run["event"] == "workflow_dispatch" and run["status"] == "completed"
            and run["conclusion"] == "success" and type(run["run_attempt"]) is int and run["run_attempt"] == 1,
            "Expected a successful first manual signing run for this exact main commit.")
    environment_id, reviewers = gate.protection()
    gate.approval(run_id, environment_id, reviewers)


def artifacts(source, run_id):
    page = gate.get(f"/actions/runs/{run_id}/artifacts")
    items = page["artifacts"]
    count = len(RAW_NAMES) + 1
    require(type(page["total_count"]) is int and page["total_count"] == count
            and isinstance(items, list) and len(items) == count,
            "Expected all four native artifacts and one signed archive.")
    files = {}
    for item in items:
        run = item["workflow_run"]
        require(gate.positive_id(run["id"]) and run["id"] == int(run_id)
                and run["head_sha"] == source and run["head_branch"] == "main"
                and run["repository_id"] == run["head_repository_id"] == gate.REPOSITORY_ID,
                "Artifact does not belong to this signing run.")
        require(item["expired"] is False and gate.positive_id(item["id"])
                and gate.positive_id(item["size_in_bytes"]) and item["size_in_bytes"] <= MAX_ARCHIVE
                and isinstance(item["digest"], str) and re.fullmatch("sha256:[0-9a-f]{64}", item["digest"]),
                "Expired artifact or invalid ID, size or SHA-256 digest.")
        files[item["name"]] = item
    require(len(files) == len({a["id"] for a in items}) == count and RAW_NAMES <= files.keys(),
            "Missing or ambiguous preview artifacts.")
    return files


def resolve():
    source, run_id = context()
    check_signing_run(source, run_id)
    files = artifacts(source, run_id)
    (name,) = files.keys() - RAW_NAMES
    prefix, suffix = "verified-preview-", "-" + source
    version = name.removeprefix(prefix).removesuffix(suffix)
    require(name == prefix + version + suffix, "Signed archive name or commit differs from this run.")
    # metadata checks preview version syntax, the exact clean checkout, notes and both key pins.
    metadata = sign.common.metadata(version, source)
    receipts = {}
    # SOURCE.json uses this exact order. Native artifacts were uploaded with archive: false.
    for platform, limit in sign.common.PACKAGES.items():
        raw = files[platform + ".bin"]
        require(raw["size_in_bytes"] <= limit, "Native preview package exceeds its platform limit.")
        receipts[platform] = dict(metadata, platform=platform, sha256=raw["digest"][7:], size=raw["size_in_bytes"])
    ref = gate.get("/git/ref/heads/main")
    require(ref["ref"] == "refs/heads/main" and ref["object"]["type"] == "commit"
            and ref["object"]["sha"] == source, "The signed commit is no longer current main.")
    return dict(version=version, source=source, run_id=run_id, artifact_id=files[name]["id"],
                artifact_name=name, artifact_digest=files[name]["digest"], receipts=receipts)


def main():
    try:
        require(len(sys.argv) == 1, "Use SIGNING_RUN_ID as the only input.")
        data = resolve()
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            output.write("".join(f"{key}={data[key]}\n" for key in OUTPUTS))
    except (gate.Refused, sign.release.Invalid) as error:
        print(error, file=sys.stderr)
        return 1
    except Exception:
        # Do not forward exceptions containing input, token, HTTP or subprocess details.
        print("Could not verify preview source. Check the run, permissions and artifacts.", file=sys.stderr)
        return 1
    print("Verified the signing run and artifact metadata. Nothing published.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
