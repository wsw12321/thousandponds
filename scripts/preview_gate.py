#!/usr/bin/env python3
"""Read-only GitHub checks before staging and again before giving a signer any secrets."""
import http.client
import json
import os
import re
import sys

REPOSITORY = "wsw12321/thousandponds"
REPOSITORY_ID = 1500988729
ENVIRONMENT = "release-preview"
CARRIER = "/releases/tags/update-preview"
MAX_RESPONSE = 2 * 1024 * 1024


class Refused(Exception):
    """Only messages written here, never API or exception text, reach the log."""


def require(condition, message):
    if not condition:
        raise Refused(message)


def get(path):
    # HTTPSConnection never follows redirects, consults proxies, or reads netrc.
    # Callers use fixed endpoints and validated repository IDs, tags and run IDs.
    api = http.client.HTTPSConnection("api.github.com", timeout=15)
    try:
        api.request("GET", f"/repos/{REPOSITORY}{path}", headers={
            "Accept": "application/vnd.github+json",
            "Cache-Control": "no-cache",
            "Authorization": "Bearer " + os.environ["GH_TOKEN"],
            "User-Agent": "ThousandPonds-preview-gate",
            "X-GitHub-Api-Version": "2022-11-28",
        })
        response = api.getresponse()
        if path == CARRIER and response.status == 404:
            # No published carrier yet. This says nothing about the repository's
            # future release policy, which an administrator must check separately.
            return None
        require(response.status == 200, "GitHub could not confirm a required release setting.")
        body = response.read(MAX_RESPONSE + 1)
        require(len(body) <= MAX_RESPONSE, "GitHub response exceeds the safety limit.")
        data = json.loads(body)
        require(isinstance(data, (dict, list)), "Unexpected GitHub response.")
        return data
    finally:
        api.close()


def positive_id(value):
    return type(value) is int and value > 0


def context():
    required = {
        "GITHUB_ACTIONS": "true",
        "GITHUB_EVENT_NAME": "workflow_dispatch",
        "GITHUB_REF_TYPE": "branch",
        "GITHUB_REF": "refs/heads/main",
        "GITHUB_REPOSITORY": REPOSITORY,
        "GITHUB_REPOSITORY_ID": str(REPOSITORY_ID),
        "GITHUB_RUN_ATTEMPT": "1",
        "STAGING_APPROVED": "true",
    }
    env = os.environ
    require(all(env.get(k) == v for k, v in required.items()),
            "Expected an approved first manual dispatch on this repository's main branch.")
    sha = env.get("EXPECTED_SHA", "")
    require(re.fullmatch("[0-9a-f]{40}", sha) and sha == env.get("GITHUB_SHA") == env.get("GITHUB_WORKFLOW_SHA"),
            "The requested source and workflow commits must match.")
    run_id = env.get("GITHUB_RUN_ID", "")
    require(re.fullmatch("[1-9][0-9]{0,19}", run_id), "Invalid workflow run ID.")
    require(re.fullmatch("[!-~]+", env.get("GH_TOKEN", "")), "A read-only GitHub token is required.")
    return sha, run_id


def protection():
    path = f"/environments/{ENVIRONMENT}"
    env = get(path)
    require(env["name"] == ENVIRONMENT and positive_id(env["id"]), "Release environment missing.")
    rule = env["deployment_branch_policy"]
    require(rule["custom_branch_policies"] is True and rule["protected_branches"] is False,
            "Select the exact main branch in the release environment.")
    policies = get(path + "/deployment-branch-policies")
    entries = policies["branch_policies"]
    require(type(policies["total_count"]) is int and policies["total_count"] == 1
            and len(entries) == 1 and entries[0].get("type") == "branch" and entries[0]["name"] == "main",
            "Only a single explicit main branch rule is allowed.")
    rules = [r for r in env["protection_rules"] if r["type"] == "required_reviewers"]
    require(len(rules) == 1, "Configure required reviewers for the release environment.")
    # No team membership or administration permissions. Only explicitly listed
    # individual reviewers can be authenticated by this read-only gate.
    users = {r["reviewer"]["id"] for r in rules[0]["reviewers"]
             if r["type"] == "User" and positive_id(r["reviewer"]["id"])}
    require(users, "Name at least one individual release reviewer.")
    return env["id"], users


def approval(run_id, environment_id, users):
    reviews = get(f"/actions/runs/{run_id}/approvals")
    require(isinstance(reviews, list), "Missing workflow approval history.")
    found = False
    for review in reviews:
        for item in review["environments"]:
            if item["name"] != ENVIRONMENT and item["id"] != environment_id:
                continue
            require(item["name"] == ENVIRONMENT and positive_id(item["id"]) and item["id"] == environment_id
                    and review["state"] == "approved" and positive_id(review["user"]["id"])
                    and review["user"]["id"] in users,
                    "Approval must match this environment and a named reviewer.")
            found = True
    require(found, "No approval for this run and protected environment.")


def gate(mode):
    sha, run_id = context()
    repo = get("")
    require(repo["id"] == REPOSITORY_ID and repo["full_name"] == REPOSITORY
            and repo["visibility"] == "public" and repo["private"] is False,
            "Expected the public ThousandPonds repository.")
    carrier = get(CARRIER)
    if carrier is not None:
        require(carrier["tag_name"] == "update-preview" and carrier.get("immutable") is False,
                "Cannot confirm that the existing preview carrier is mutable.")
    env_id, users = protection()
    if mode == "approved":
        require(os.environ.get("EXPECTED_ENVIRONMENT_ID") == str(env_id),
                "The protected environment changed after preflight.")
        approval(run_id, env_id, users)
    # Read last so a main update while builds or human approval were pending
    # cannot silently redirect the signer to different code.
    ref = get("/git/ref/heads/main")
    require(ref["ref"] == "refs/heads/main" and ref["object"]["type"] == "commit"
            and ref["object"]["sha"] == sha, "The approved commit is no longer current main.")
    if mode == "check":
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            output.write(f"environment_id={env_id}\n")


def main():
    try:
        require(len(sys.argv) == 2 and sys.argv[1] in ("check", "approved"),
                "Usage: preview_gate.py check | approved")
        gate(sys.argv[1])
    except Refused as error:
        print(error, file=sys.stderr)
        return 1
    except (OSError, http.client.HTTPException, ValueError, LookupError, TypeError, AttributeError, RecursionError):
        print("Release gate failed. Check read permissions, API availability and settings.", file=sys.stderr)
        return 1
    print("Preview release gate passed. No assets were published.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
