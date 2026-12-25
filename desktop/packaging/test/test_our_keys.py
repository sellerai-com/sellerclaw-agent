"""The public halves in the tree: what people's computers will believe for years."""

from __future__ import annotations

import base64
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent


def test_the_program_knows_the_key_of_its_updates() -> None:
    config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    comment, key = base64.b64decode(config["plugins"]["updater"]["pubkey"], validate=True).decode().splitlines()

    assert comment.startswith("untrusted comment: minisign public key")
    assert base64.b64decode(key, validate=True)[:2] == b"Ed"
    assert len(base64.b64decode(key)) == 42


def test_the_package_brings_public_halves_only() -> None:
    text = (ROOT / "packaging/linux/sellerclaw.asc").read_text(encoding="ascii")

    assert text.startswith("-----BEGIN PGP PUBLIC KEY BLOCK-----")
    assert "PRIVATE" not in text
