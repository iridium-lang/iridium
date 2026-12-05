#!/usr/bin/env python3
"""Build the Iridium Windows `.exe` setup installer using Inno Setup (ISCC.exe).

Usage:
    python packaging/windows/build-setup.py [--out DIR] [--binary PATH] [--skip-build]
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
WIN_DIR = REPO / "packaging" / "windows"


def cargo_version() -> str:
    text = (REPO / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        sys.exit("could not find package version in Cargo.toml")
    return match.group(1)


def find_iscc() -> Path:
    candidates = [
        shutil.which("ISCC"),
        shutil.which("iscc"),
        r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        r"C:\Program Files\Inno Setup 6\ISCC.exe",
    ]
    for c in candidates:
        if c and Path(c).exists():
            return Path(c)
    sys.exit(
        "Inno Setup compiler (ISCC.exe) not found. "
        "Install Inno Setup 6 or add ISCC.exe to PATH."
    )


def find_binary(explicit: str | None, skip_build: bool) -> Path:
    if explicit:
        p = Path(explicit).resolve()
        if not p.exists():
            sys.exit(f"specified binary not found: {p}")
        return p

    gnu_bin = REPO / "target" / "x86_64-pc-windows-gnu" / "release" / "ir.exe"
    native_bin = REPO / "target" / "release" / "ir.exe"

    if not skip_build:
        cmd = [
            "cargo",
            "build",
            "--release",
            "--locked",
            "-p",
            "ir-driver",
            "--target",
            "x86_64-pc-windows-gnu",
        ]
        print("+", " ".join(cmd), flush=True)
        subprocess.run(cmd, cwd=REPO, check=True)

    for p in (gnu_bin, native_bin):
        if p.exists():
            return p
    sys.exit("ir.exe not found; build it first or omit --skip-build")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(REPO / "dist"))
    ap.add_argument("--binary", default=None)
    ap.add_argument("--skip-build", action="store_true")
    args = ap.parse_args()

    version = os.environ.get("IRIDIUM_PKGVER") or cargo_version()
    binary = find_binary(args.binary, args.skip_build)
    iscc = find_iscc()
    outdir = Path(args.out).resolve()
    outdir.mkdir(parents=True, exist_ok=True)

    iss = WIN_DIR / "iridium-setup.iss"
    cmd = [
        str(iscc),
        f"/DMyAppVersion={version}",
        f"/DRepoRoot={REPO}",
        f"/DBinaryPath={binary}",
        f"/DOutputDir={outdir}",
        str(iss),
    ]
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=WIN_DIR, check=True)

    setup_exe = outdir / f"iridium-{version}-x86_64-setup.exe"
    print(f"\nsetup installer: {setup_exe}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
