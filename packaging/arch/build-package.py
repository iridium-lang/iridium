#!/usr/bin/env python3
"""Build the Iridium Arch package (`.pkg.tar.zst`) without makepkg.

Mirrors `packaging/arch/PKGBUILD` (same payload layout) for machines
that have cargo and python3 + zstandard but no pacman/makepkg. The
result is byte-deterministic: every entry is owned by root:root and all
mtimes and the builddate are pinned to a fixed source date.

Usage:
    python3 packaging/arch/build-package.py [--out DIR] [--skip-tests]

The version comes from Cargo.toml and can be overridden with
IRIDIUM_PKGVER (CI sets it from the release tag). The release number
defaults to 1 and can be overridden with IRIDIUM_PKGREL.

Requires: cargo (with the Rust toolchain), python3-zstandard, strip.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import io
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

try:
    import zstandard
except ImportError:
    sys.exit("python module 'zstandard' is required (pip install zstandard)")

REPO = Path(__file__).resolve().parent.parent.parent
ARCH_DIR = REPO / "packaging" / "arch"

PKGNAME = "iridium"
ARCH = "x86_64"
URL = "https://iridium-lang.github.io"
PKGDESC = (
    "Iridium: Lua-like syntax with Rust-like memory safety — "
    "interpreter and native compiler"
)
# Fixed source date keeps the build reproducible.
SOURCE_DATE = dt.datetime(2026, 12, 5, tzinfo=dt.timezone.utc)
EPOCH = int(SOURCE_DATE.timestamp())
BIN_MODE = 0o755
DOC_MODE = 0o644


def cargo_version() -> str:
    text = (REPO / "Cargo.toml").read_text()
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        sys.exit("could not find the package version in Cargo.toml")
    return match.group(1)


def pkgbuild_pkgrel() -> str:
    text = (ARCH_DIR / "PKGBUILD").read_text()
    match = re.search(r"^pkgrel=(\d+)\s*$", text, re.MULTILINE)
    if not match:
        sys.exit("could not find pkgrel in packaging/arch/PKGBUILD")
    return match.group(1)


PKGVER = os.environ.get("IRIDIUM_PKGVER") or cargo_version()
PKGREL = os.environ.get("IRIDIUM_PKGREL") or pkgbuild_pkgrel()
if not PKGREL.isdigit():
    sys.exit(f"IRIDIUM_PKGREL must be a whole number, got {PKGREL!r}")


def run(cmd: list[str], **kw) -> None:
    print("+", " ".join(str(c) for c in cmd), flush=True)
    subprocess.run([str(c) for c in cmd], check=True, **kw)


def install_file(src: Path, dst: Path, mode: int) -> None:
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(src, dst)
    os.chmod(dst, mode)


def stage(pkgroot: Path, binary: Path) -> list[str]:
    """Stage the package filesystem; returns the payload arcnames."""
    entries: list[str] = []

    def add(src: Path, arc: str, mode: int) -> None:
        install_file(src, pkgroot / arc, mode)
        entries.append(arc)

    add(binary, "usr/bin/ir", BIN_MODE)
    add(REPO / "LICENSE", "usr/share/licenses/iridium/LICENSE", DOC_MODE)
    add(REPO / "README.md", "usr/share/doc/iridium/README.md", DOC_MODE)
    for doc in sorted((REPO / "docs").glob("*.md")):
        add(doc, f"usr/share/doc/iridium/{doc.name}", DOC_MODE)
    for ex in sorted((REPO / "examples").rglob("*.ir")):
        rel = ex.relative_to(REPO / "examples").as_posix()
        add(ex, f"usr/share/iridium/examples/{rel}", DOC_MODE)
    # Real VS Code package, installed by the pacman hook via `code --install-extension`.
    vsix = pkgroot.parent / "iridium.vsix"
    run([sys.executable, ARCH_DIR / "make-vsix.py", vsix])
    add(vsix, "usr/share/iridium/editors/iridium.vsix", DOC_MODE)
    for editor in ("vscode", "zed"):
        ed_root = REPO / "editors" / editor
        for f in sorted(ed_root.rglob("*")):
            if f.is_file():
                rel = f.relative_to(ed_root).as_posix()
                add(f, f"usr/share/iridium/editors/{editor}/{rel}", DOC_MODE)
    return entries


def pkginfo(pkgroot: Path) -> str:
    # size = total bytes of payload files, rounded up per 1K block like du -sk
    size = 0
    for path in pkgroot.rglob("*"):
        if path.is_file():
            size += (path.stat().st_size + 1023) // 1024 * 1024
        elif path.is_dir():
            size += 4096
    lines = [
        f"pkgname = {PKGNAME}",
        f"pkgbase = {PKGNAME}",
        f"pkgver = {PKGVER}-{PKGREL}",
        f"pkgdesc = {PKGDESC}",
        f"url = {URL}",
        f"builddate = {EPOCH}",
        "packager = Iridium contributors",
        f"size = {size}",
        f"arch = {ARCH}",
        "license = MIT",
        "optdepend = gcc: link native executables produced by ir build",
    ]
    return "\n".join(lines) + "\n"


def mtree(pkgroot: Path) -> str:
    """Generate an .MTREE (mtree format) over the package contents."""

    def digest(path: Path) -> tuple[str, str]:
        data = path.read_bytes()
        return (hashlib.md5(data).hexdigest(), hashlib.sha256(data).hexdigest())

    lines = ["#mtree"]
    seen_dirs: set[str] = set()
    files: list[tuple[str, Path]] = []
    for path in sorted(pkgroot.rglob("*")):
        arc = path.relative_to(pkgroot).as_posix()
        parts = arc.split("/")
        for i in range(1, len(parts)):
            d = "/".join(parts[:i])
            if d not in seen_dirs:
                seen_dirs.add(d)
                lines.append(
                    f"./{d} type=dir uid=0 gid=0 mode=755 time={EPOCH}.000000000"
                )
        if path.is_file():
            files.append((arc, path))

    for arc, path in sorted(files):
        md5, sha = digest(path)
        mode = BIN_MODE if arc == "usr/bin/ir" else DOC_MODE
        lines.append(
            f"./{arc} type=file uid=0 gid=0 mode={mode:o} "
            f"size={path.stat().st_size} time={EPOCH}.000000000 "
            f"md5digest={md5} sha256digest={sha}"
        )
    return "\n".join(lines) + "\n"


def make_tar(pkgroot: Path, out: Path) -> None:
    """Deterministic .pkg.tar.zst: metadata first, then dirs, then payload."""
    meta = [".PKGINFO", ".INSTALL", ".MTREE"]
    dirs = sorted(
        p.relative_to(pkgroot).as_posix()
        for p in pkgroot.rglob("*")
        if p.is_dir()
    )
    payload = sorted(
        p.relative_to(pkgroot).as_posix()
        for p in pkgroot.rglob("*")
        if p.is_file() and p.relative_to(pkgroot).as_posix() not in meta
    )
    modes = {"usr/bin/ir": BIN_MODE}

    cctx = zstandard.ZstdCompressor(level=19)
    with open(out, "wb") as raw:
        with cctx.stream_writer(raw, closefd=False) as zfh:
            with tarfile.open(fileobj=zfh, mode="w|", format=tarfile.GNU_FORMAT) as tf:
                def add_file(arc: str) -> None:
                    path = pkgroot / arc
                    st = path.stat()
                    ti = tarfile.TarInfo(arc)
                    ti.size = st.st_size
                    ti.mtime = EPOCH
                    ti.uid = 0
                    ti.gid = 0
                    ti.uname = "root"
                    ti.gname = "root"
                    ti.mode = modes.get(arc, DOC_MODE)
                    ti.type = tarfile.REGTYPE
                    with open(path, "rb") as fh:
                        tf.addfile(ti, fh)

                for arc in meta:
                    add_file(arc)
                for arc in dirs:
                    ti = tarfile.TarInfo(arc + "/")
                    ti.type = tarfile.DIRTYPE
                    ti.mode = 0o755
                    ti.mtime = EPOCH
                    ti.uid = 0
                    ti.gid = 0
                    ti.uname = "root"
                    ti.gname = "root"
                    tf.addfile(ti)
                for arc in payload:
                    add_file(arc)


def verify(out: Path, expected: list[str]) -> None:
    # read the whole package into memory so members can be checked in any
    # order (streaming tar access cannot seek backwards)
    blob = zstandard.ZstdDecompressor().stream_reader(open(out, "rb")).read()
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:") as tf:
        names = tf.getnames()
        assert names[0] == ".PKGINFO", f"first entry is {names[0]}, expected .PKGINFO"
        assert len(names) == len(set(names)), "duplicate archive members"
        digests: dict[str, tuple[str, int]] = {}
        for member in tf.getmembers():
            f = tf.extractfile(member)
            data = f.read() if f else b""
            digests[member.name] = (hashlib.sha256(data).hexdigest(), member.size)
            assert member.uid == 0 and member.gid == 0, member.name
        info = tf.extractfile(".PKGINFO").read().decode()
        install = tf.extractfile(".INSTALL").read().decode()
        mtree_data = tf.extractfile(".MTREE").read().decode()

    for line in (
        f"pkgname = {PKGNAME}",
        f"pkgver = {PKGVER}-{PKGREL}",
        f"arch = {ARCH}",
        "license = MIT",
        f"url = {URL}",
        "optdepend = gcc: link native executables produced by ir build",
    ):
        assert line in info.splitlines(), line
    assert "depend = gcc" not in info.splitlines(), "gcc must not be a hard dependency"
    assert URL in install, "install hook does not point at the docs site"

    for name in expected:
        assert name in digests, f"missing in package: {name}"

    # cross-check .MTREE sha256 digests and sizes against the tar contents
    checked = 0
    for line in mtree_data.splitlines()[1:]:
        fields = dict(p.split("=", 1) for p in line.split()[1:] if "=" in p)
        if fields.get("type") != "file":
            continue
        name = line.split()[0][2:]  # strip leading ./
        sha, size = digests[name]
        assert fields["sha256digest"] == sha, f"mtree sha256 mismatch: {name}"
        assert int(fields["size"]) == size, f"mtree size mismatch: {name}"
        checked += 1
    print(f"verified: {len(digests)} entries, {checked} mtree digests OK")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(REPO / "dist"))
    ap.add_argument("--skip-tests", action="store_true")
    args = ap.parse_args()

    # 1. build + test
    run(["cargo", "build", "--release", "--locked", "-p", "ir-driver"], cwd=REPO)
    if not args.skip_tests:
        run(["cargo", "test", "--release", "--locked", "-p", "ir-driver"], cwd=REPO)
    binary = REPO / "target/release/ir"
    assert binary.exists(), "compiler binary missing"

    with tempfile.TemporaryDirectory(prefix="iridium-pkg-") as tmp:
        tmpdir = Path(tmp)
        stripped = tmpdir / "ir"
        shutil.copy2(binary, stripped)
        run(["strip", str(stripped)])

        pkgroot = tmpdir / "pkgroot"
        pkgroot.mkdir()
        payload = stage(pkgroot, stripped)

        # 2. metadata files
        (pkgroot / ".INSTALL").write_text((ARCH_DIR / "iridium.install").read_text())
        (pkgroot / ".PKGINFO").write_text(pkginfo(pkgroot))
        (pkgroot / ".MTREE").write_text(mtree(pkgroot))
        for name in (".INSTALL", ".PKGINFO", ".MTREE"):
            os.utime(pkgroot / name, (EPOCH, EPOCH))

        # 3. E2E: run the staged compiler on the packaged example
        staged_ir = pkgroot / "usr/bin/ir"
        version = subprocess.run([str(staged_ir), "--version"], capture_output=True, text=True)
        assert version.returncode == 0, version.stderr
        print(f"staged ir --version: {version.stdout.strip()}")
        run(
            [str(staged_ir), "run", str(pkgroot / "usr/share/iridium/examples/hello.ir")],
            cwd=tmpdir,
        )
        print("E2E: packaged example ran OK")

        # 4. package
        outdir = Path(args.out)
        outdir.mkdir(parents=True, exist_ok=True)
        out = outdir / f"{PKGNAME}-{PKGVER}-{PKGREL}-{ARCH}.pkg.tar.zst"
        make_tar(pkgroot, out)

        expected = payload + [".PKGINFO", ".INSTALL", ".MTREE"]
        verify(out, expected)

        size = out.stat().st_size
        sha = hashlib.sha256(out.read_bytes()).hexdigest()
        print()
        print(f"package : {out}")
        print(f"size    : {size} bytes")
        print(f"sha256  : {sha}")

    return 0


if __name__ == "__main__":
    sys.exit(main())
