#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build one Core development kit and return its extracted path and inventory digest."""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import stat
import subprocess
import sys
import tempfile
import zipfile


def git(core, *args):
    return subprocess.check_output(["git", "-C", str(core), *args], text=True).strip()


def build_kit(core, profile, out):
    core, out = core.resolve(), out.resolve()
    if not (core / "sdk" / "package.py").is_file():
        raise ValueError(f"no sco-core checkout at {core}; run git submodule update --init or set SCO_CORE_DIR")
    commit = git(core, "rev-parse", "HEAD")
    version = (core / "sdk" / "DEVELOPMENT_VERSION").read_text(encoding="ascii").strip()
    manifest = json.loads((core / "sdk" / "components.json").read_text(encoding="utf-8"))
    name = manifest["profiles"][profile]["zip"].format(version=version)
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out) as scratch:
        scratch = Path(scratch)
        subprocess.run([sys.executable, str(core / "sdk" / "package.py"), "--development",
                        "--profile", profile, "--out", str(scratch)],
                       cwd=core, stdout=sys.stderr, check=True)
        if git(core, "rev-parse", "HEAD") != commit:
            raise ValueError("sco-core changed while packaging")
        with zipfile.ZipFile(scratch / (name + ".zip")) as archive:
            names = set()
            for entry in archive.infolist():
                path = PurePosixPath(entry.filename)
                mode = stat.S_IFMT(entry.external_attr >> 16)
                key = str(path).casefold()
                if (len(path.parts) < 2 or path.parts[0] != name or ".." in path.parts
                        or "\\" in entry.filename or ":" in entry.filename or key in names
                        or entry.filename != path.as_posix() or mode not in (0, stat.S_IFREG)):
                    raise ValueError(f"invalid Core package entry: {entry.filename}")
                names.add(key)
            inventory = hashlib.sha256(archive.read(f"{name}/SHA256SUMS")).hexdigest()
            compatibility = hashlib.sha256(archive.read(f"{name}/COMPATIBILITY.json")).hexdigest()
            # The Git commit identifies the source; the inventory distinguishes emitted bytes
            # (for example clean checkouts with different Git line-ending settings).
            destination = out / commit / inventory / name
            if not destination.exists():
                archive.extractall(scratch)
                destination.parent.mkdir(parents=True, exist_ok=True)
                (scratch / name).rename(destination)
    return {"path": destination.as_posix(), "commit": commit, "inventory": inventory,
            "compatibility": compatibility}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--core", type=Path, required=True)
    parser.add_argument("--profile", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(build_kit(args.core, args.profile, args.out)))
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        parser.exit(1, f"sco-core kit: {error}\n")


if __name__ == "__main__":
    main()
