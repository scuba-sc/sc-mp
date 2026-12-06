# SPDX-License-Identifier: GPL-3.0-only
"""Snapshot the Git-visible sc-mp checkout used to configure a STAR build."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys


def source_identity(repo):
    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args], timeout=15)

    head = git("rev-parse", "HEAD").strip().decode("ascii")
    diff = git("diff", "--binary", "--no-ext-diff", "--no-textconv", "--no-color", "--ignore-submodules=none", head, "--")
    untracked = git("ls-files", "--others", "--exclude-standard", "-z").split(b"\0")[:-1]
    digest = hashlib.sha256(hashlib.sha256(diff).digest())
    for name in sorted(untracked):
        path = Path(repo) / os.fsdecode(name)
        digest.update(name + b"\0")
        if path.is_symlink():
            digest.update(b"L" + hashlib.sha256(os.fsencode(os.readlink(path))).digest())
        else:
            with path.open("rb") as stream:
                digest.update(b"F" + hashlib.file_digest(stream, "sha256").digest())
    return {"head": head, "dirty": bool(diff or untracked), "tree_sha256": digest.hexdigest()}


if __name__ == "__main__":
    print(json.dumps(source_identity(Path(sys.argv[1])), separators=(",", ":")))
