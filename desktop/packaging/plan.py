"""Decides what a release can publish, from the secrets of the repository and the keys in the tree.

    python3 packaging/plan.py

Prints `mac`, `windows` and `apt` as lines for `$GITHUB_OUTPUT`, and the reasons to the log. A system
without any of its secrets is built unsigned and not published. With only some of them it is a mistake,
and the release stops before anything is out.
"""

from __future__ import annotations

import json
import os
import sys
from collections.abc import Mapping
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
#: Signs the updates of both systems. Its password may be empty.
UPDATER = ("TAURI_SIGNING_PRIVATE_KEY",)
NEEDS = {
    "mac": (
        "APPLE_CERTIFICATE",
        "APPLE_CERTIFICATE_PASSWORD",
        "APPLE_SIGNING_IDENTITY",
        "APPLE_API_KEY",
        "APPLE_API_ISSUER",
        "APPLE_API_KEY_P8",
    ),
    "windows": (
        "AZURE_TENANT_ID",
        "AZURE_CLIENT_ID",
        "AZURE_CLIENT_SECRET",
        "AZURE_ARTIFACT_SIGNING_ENDPOINT",
        "AZURE_ARTIFACT_SIGNING_ACCOUNT",
        "AZURE_ARTIFACT_SIGNING_CERTIFICATE_PROFILE",
    ),
    "apt": ("APT_GPG_PRIVATE_KEY",),
}


def decide(env: Mapping[str, str], root: Path) -> tuple[dict[str, bool], list[str]]:
    config = json.loads((root / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    updater_key = not config["plugins"]["updater"]["pubkey"].startswith("REPLACE")
    apt_key = (root / "packaging/linux/sellerclaw.asc").is_file()

    ready, reasons = {}, []
    for part, names in NEEDS.items():
        wanted = names if part == "apt" else names + UPDATER
        missing = [name for name in wanted if not env.get(name)]
        if missing and any(env.get(name) for name in names):
            raise SystemExit(f"{part}: some secrets are set and these are not: {', '.join(missing)}")
        if missing:
            reasons.append(f"{part}: not published, there is no {', '.join(missing)}")
        elif part == "apt" and not apt_key:
            raise SystemExit("apt: the secret key is set, and packaging/linux/sellerclaw.asc is not in the tree")
        elif part != "apt" and not updater_key:
            raise SystemExit(f"{part}: the updater's public key is not in src-tauri/tauri.conf.json")
        ready[part] = not missing
    if apt_key and not ready["apt"]:
        raise SystemExit("apt: the package would name a repository that nobody signs: APT_GPG_PRIVATE_KEY is not set")
    return ready, reasons


def main() -> None:
    ready, reasons = decide(os.environ, ROOT)
    print(*reasons, sep="\n", file=sys.stderr)
    for part, yes in ready.items():
        print(f"{part}={str(yes).lower()}")


if __name__ == "__main__":
    main()
