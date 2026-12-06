#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check relay configure-time source protection, including with tests disabled."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    root, cmake, checkout = sys.argv[1:]
    with tempfile.TemporaryDirectory(prefix="sc-mp-boundary-config-") as temp:
        build = Path(temp) / "build"
        args = [cmake, "-S", root, "-B", str(build), "-G", "Unix Makefiles",
                "-DSC_MP_BUILD_TESTS=OFF", "-DSC_MP_BUILD_RELAY=ON"]

        def configure(extra=(f"-DSCO_CORE_DIR={checkout}",), **kwargs):
            return subprocess.run(args + list(extra), text=True, stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT, timeout=90, **kwargs)

        def refused(result, expected, label):
            if result.returncode == 0 or expected not in " ".join(result.stdout.split()):
                raise RuntimeError(f"{label} was not refused as expected:\n{result.stdout}")
            print(f"ok   {label} refused")

        refused(configure((f"-DSCO_CORE_DIR={build / 'not-core'}",)),
                "No sco-core checkout", "missing Core override")
        result = configure(("-USCO_CORE_DIR",), env={**os.environ, "SCO_CORE_DIR": checkout})
        if result.returncode:
            raise RuntimeError(f"Core environment override failed:\n{result.stdout}")
        print("ok   Core environment override accepted with tests disabled")
        kit, = (build / "_sdk").glob("*/*/sco-sdk-core-source-*")
        # A changed SDK CMakeLists must be rejected before it can execute.
        cmakelists = kit / "CMakeLists.txt"
        original = cmakelists.read_bytes()
        cmakelists.write_text('message(FATAL_ERROR "UNTRUSTED_CONFIG_EXECUTED")\n')
        try:
            result = configure()
            refused(result, "core-source development kit extraction file changed", "modified kit CMakeLists")
            if "UNTRUSTED_CONFIG_EXECUTED" in result.stdout:
                raise RuntimeError("untrusted kit CMakeLists ran")
        finally:
            cmakelists.write_bytes(original)

        for relative in ("COMPATIBILITY.json", "include/sco/net/udp.h",
                         "src/net/udp_posix.cpp", "src/net/udp_win.cpp"):
            target = kit / relative
            original = target.read_bytes()
            target.write_bytes(original + b"\n")
            try:
                refused(configure(), "core-source development kit extraction file changed", f"modified {relative}")
            finally:
                target.write_bytes(original)

        extra = kit / ".unreviewed-hidden-file"
        extra.write_text("extra")
        try:
            refused(configure(), "missing or extra files", "extra hidden kit file")
        finally:
            extra.unlink()

        sdk, = (p for p in (build / "_sdk").glob("*/*/sco-sdk-*") if p != kit)
        for relative, expected in (("include/sco_api.h", "legacy development kit extraction file changed"),
                                   ("SHA256SUMS", "legacy development kit inventory changed")):
            target = sdk / relative
            original = target.read_bytes()
            target.write_bytes(original + b"\n")
            try:
                refused(configure(), expected, f"modified SDK {relative}")
            finally:
                target.write_bytes(original)
        extra = sdk / ".unreviewed-hidden-file"
        extra.write_text("extra")
        try:
            refused(configure(), "legacy development kit extraction has missing or extra files", "extra hidden SDK file")
        finally:
            extra.unlink()

        # On POSIX, also cover a symlinked intermediate directory.
        net = kit / "src/net"
        saved = kit / "src/net.saved"
        net.rename(saved)
        try:
            os.symlink("net.saved", net)
            refused(configure(), "symbolic link", "symlinked source directory")
        finally:
            if net.is_symlink():
                net.unlink()
            saved.rename(net)

        result = configure()
        if result.returncode:
            raise RuntimeError(f"restored kit configure failed:\n{result.stdout}")
        print("ok   restored kit accepted")

        # Switch the existing build to the same commit with different checkout bytes.
        alternate = Path(temp) / "core-alternate"
        subprocess.run(["git", "init", "-q", str(alternate)], check=True)
        git = ["git", "-C", str(alternate)]
        subprocess.run(git + ["fetch", "-q", "--depth=1", "--no-tags", checkout, "HEAD"], check=True)
        original_header = (Path(checkout) / "include/sco_api.h").read_bytes()
        alternate_eol = "lf" if b"\r\n" in original_header else "crlf"
        attributes = alternate / ".git" / "info" / "attributes"
        attributes.write_text(f"include/sco_api.h text eol={alternate_eol}\n", encoding="ascii")
        subprocess.run(git + ["checkout", "-q", "--detach", "FETCH_HEAD"], check=True)
        result = configure((f"-DSCO_CORE_DIR={alternate}",))
        if result.returncode:
            raise RuntimeError(f"byte-distinct Core override refused:\n{result.stdout}")
        alternate_sdk, = (p for p in (build / "_sdk" / sdk.parent.parent.name).glob("*/sco-sdk-*")
                          if p.name == sdk.name and p != sdk)
        new_header = (alternate_sdk / "include/sco_api.h").read_bytes()
        if new_header == original_header or new_header != (alternate / "include/sco_api.h").read_bytes():
            raise RuntimeError("different checkout bytes did not reach a distinct plugin SDK")
        print("ok   same-commit Core override with different bytes has its own verified kit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
