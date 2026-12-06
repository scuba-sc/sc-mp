#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Advance the Core gitlink and regenerate its development kits."""

import argparse
from pathlib import Path
import subprocess
import sys

sys.dont_write_bytecode = True
from build_core_kit import build_kit, git

ROOT = Path(__file__).resolve().parents[1]
CORE_PATH = "external/sco-core"


def run(root, *args):
    subprocess.run(["git", "-C", str(root), *args], check=True)


def versions(core):
    return tuple((core / "sdk" / name).read_text(encoding="ascii").strip()
                 for name in ("VERSION", "DEVELOPMENT_VERSION"))


def update(revision):
    core = ROOT / CORE_PATH
    if not (core / ".git").exists():
        run(ROOT, "submodule", "update", "--init", "--", CORE_PATH)
    if git(core, "status", "--porcelain", "--untracked-files=all"):
        raise ValueError(f"{CORE_PATH} has uncommitted changes; commit them before updating")
    old = git(core, "rev-parse", "HEAD")
    old_branch = git(core, "rev-parse", "--abbrev-ref", "HEAD")
    old_version = versions(core)
    run(core, "fetch", "origin")
    name = revision.removeprefix("refs/heads/")
    candidates = (f"origin/{name}", revision) if not name.startswith("origin/") else (revision,)
    for candidate in candidates:
        resolved = subprocess.run(["git", "-C", str(core), "rev-parse", "--verify", "--quiet",
                                   "--end-of-options", candidate + "^{commit}"],
                                  capture_output=True, text=True, check=False)
        if resolved.returncode == 0:
            new = resolved.stdout.strip()
            break
    else:
        raise ValueError(f"Core revision not found after fetching origin: {revision}")
    output = Path(git(ROOT, "rev-parse", "--path-format=absolute", "--git-path", "sc-mp-core-kits"))
    if old != new:
        run(core, "checkout", "--detach", new)
    try:
        new_version = versions(core)
        kits = [build_kit(core, profile, output) for profile in ("legacy", "core-source")]
    except Exception:
        if old != new:
            run(core, "checkout", "--detach", old) if old_branch == "HEAD" else run(core, "checkout", old_branch)
        raise
    print(f"{CORE_PATH}: {old} ({', '.join(old_version)}) → {new} ({', '.join(new_version)})")
    for kit in kits:
        print(kit["path"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rev", default="origin/main", help="Core commit or branch (default: origin/main)")
    args = parser.parse_args()
    try:
        update(args.rev)
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"update_core: {error}\n")


if __name__ == "__main__":
    main()
