#!/usr/bin/env python3
"""Render GitHub release notes from the Conventional Commits between tags."""

import os
import re
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


tag = sys.argv[1]
previous = subprocess.run(
    ["git", "describe", "--abbrev=0", "--match", "v[0-9]*.[0-9]*.[0-9]*",
     "--exclude", tag, tag],
    text=True, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    check=False,
).stdout.strip()
revision = f"{previous}..{tag}" if previous else tag
groups = {name: {} for name in ("Breaking changes", "Features", "Fixes", "Other changes")}
for commit in git("log", "--format=%s%n%b%x00", revision).split("\0"):
    subject, _, body = commit.strip().partition("\n")
    match = re.fullmatch(r"([a-z]+)(?:\(([^)]+)\))?(!)?: (.+)", subject)
    if not match:
        continue
    kind, scope, breaking, description = match.groups()
    if kind == "chore" and scope == "release":
        continue
    breaking_details = re.findall(r"^BREAKING[ -]CHANGE: (.+)", body, re.MULTILINE)
    section = "Breaking changes" if breaking or breaking_details else {
        "feat": "Features", "fix": "Fixes",
    }.get(kind, "Other changes")
    entry = f"**{scope}**: {description}" if scope else description
    if breaking_details:
        entry += " — " + " ".join(breaking_details)
    groups[section][entry] = None

for section, entries in groups.items():
    if entries:
        print(f"## {section}\n")
        for entry in entries:
            print(f"- {entry}")
        print()

repository = os.environ["GITHUB_REPOSITORY"]
server = os.environ.get("GITHUB_SERVER_URL", "https://github.com")
if previous:
    print(f"[Full changelog]({server}/{repository}/compare/{previous}...{tag})")
else:
    print(f"[Release source]({server}/{repository}/tree/{tag})")
