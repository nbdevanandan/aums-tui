#!/usr/bin/env python3
"""Update the pinned release version and generate AUR .SRCINFO."""

from __future__ import annotations

import hashlib
import re
import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) != 4:
        raise SystemExit("usage: update_metadata.py PACKAGE_DIR VERSION ARCHIVE_SHA256")

    package_dir = Path(sys.argv[1])
    version = sys.argv[2]
    archive_sha256 = sys.argv[3].lower()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise SystemExit(f"unsupported release version: {version}")
    if not re.fullmatch(r"[0-9a-f]{64}", archive_sha256):
        raise SystemExit("archive checksum must be a SHA-256 hex digest")

    pkgbuild_path = package_dir / "PKGBUILD"
    pkgbuild = pkgbuild_path.read_text(encoding="utf-8")
    if len(re.findall(r"(?m)^pkgver=", pkgbuild)) != 1:
        raise SystemExit("PKGBUILD must contain exactly one pkgver assignment")
    pkgbuild, version_count = re.subn(
        r"(?m)^pkgver=.*$", f"pkgver={version}", pkgbuild, count=1
    )
    if version_count != 1:
        raise SystemExit("PKGBUILD must contain exactly one pkgver assignment")

    checksum_pattern = r"(?m)^(\s*)'([0-9a-f]{64})'(\s*)$"
    pkgbuild, checksum_count = re.subn(
        checksum_pattern,
        lambda match: f"{match.group(1)}'{archive_sha256}'{match.group(3)}",
        pkgbuild,
        count=1,
    )
    if checksum_count != 1:
        raise SystemExit("PKGBUILD must list the archive checksum first")
    pkgbuild_path.write_text(pkgbuild, encoding="utf-8")

    license_hash = hashlib.sha256((package_dir / "LICENSE-app").read_bytes()).hexdigest()
    archive_name = f"aums-linux-x86_64-{version}.tar.gz"
    archive_url = (
        "https://github.com/nbdevanandan/aums-tui/releases/download/"
        f"v{version}/aums-linux-x86_64.tar.gz"
    )
    srcinfo = f"""pkgbase = aums-tui-bin
\tpkgdesc = Fast Rust CLI and inline TUI for Amrita University AUMS
\tpkgver = {version}
\tpkgrel = 1
\turl = https://github.com/nbdevanandan/aums-tui
\tarch = x86_64
\tlicense = GPL-3.0-or-later
\tdepends = dbus
\toptdepends = libnotify: desktop notifications with --notify
\tsource = {archive_name}::{archive_url}
\tsource = LICENSE-app
\tsha256sums = {archive_sha256}
\tsha256sums = {license_hash}

pkgname = aums-tui-bin
"""
    (package_dir / ".SRCINFO").write_text(srcinfo, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
