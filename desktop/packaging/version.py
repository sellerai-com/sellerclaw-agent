"""Puts the version of a release tag into the program. The tag is the only place it is written by hand.

    python3 packaging/version.py desktop-v0.2.0
    python3 packaging/version.py desktop-v0.3.0-beta.1

Changes `Cargo.toml` and `Cargo.lock`, where Tauri and both binaries take it from, and prints
`version`, `prerelease` and `deb_version` as lines for `$GITHUB_OUTPUT`.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TAG = re.compile(r"desktop-v((?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*))(-beta\.[1-9]\d*)?")
PACKAGES = ("sellerclaw-desktop", "sellerclaw-desktop-core")


def parse(tag: str) -> tuple[str, bool, str]:
    """The version, whether it is a beta, and the version as Debian sorts it."""
    match = TAG.fullmatch(tag)
    if match is None:
        raise SystemExit(f"{tag!r} is not desktop-vX.Y.Z or desktop-vX.Y.Z-beta.N")
    stable, beta = match.group(1), match.group(2) or ""
    # For dpkg 0.2.0-beta.1 is newer than 0.2.0, and 0.2.0~beta.1 is older.
    return stable + beta, bool(beta), stable + beta.replace("-", "~", 1)


def stamp(root: Path, version: str) -> None:
    _change(root / "Cargo.toml", r'(?m)(^\[workspace\.package\]\nversion = ")[^"]+', version)
    for package in PACKAGES:
        _change(root / "Cargo.lock", rf'(?m)(^name = "{package}"\nversion = ")[^"]+', version)


def _change(path: Path, pattern: str, version: str) -> None:
    text, count = re.subn(pattern, rf"\g<1>{version}", path.read_text(encoding="utf-8"))
    if count != 1:
        raise SystemExit(f"{path}: {count} places for the version instead of one")
    path.write_text(text, encoding="utf-8", newline="\n")


def main() -> None:
    if len(sys.argv) != 2:
        raise SystemExit(__doc__)
    version, prerelease, deb_version = parse(sys.argv[1])
    stamp(ROOT, version)
    print(f"version={version}\nprerelease={str(prerelease).lower()}\ndeb_version={deb_version}")


if __name__ == "__main__":
    main()
