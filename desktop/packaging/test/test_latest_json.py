from __future__ import annotations

from collections.abc import Callable
from pathlib import Path

import latest_json
import pytest

URL = "https://example.com/download/desktop-v0.2.0"
Sign = Callable[..., str]


def test_one_file_for_both_kinds_of_mac(tmp_path: Path, signed: Sign) -> None:
    signature = signed(tmp_path, "SellerClaw.app.tar.gz")

    made = latest_json.manifest(tmp_path, "0.2.0", URL)

    assert made is not None and made["version"] == "0.2.0"
    entry = {"url": f"{URL}/SellerClaw.app.tar.gz", "signature": signature}
    assert made["platforms"] == {"darwin-aarch64": entry, "darwin-x86_64": entry}


def test_leaves_out_what_is_not_published(tmp_path: Path, signed: Sign) -> None:
    signed(tmp_path, "SellerClaw_0.2.0_x64-setup.exe")
    (tmp_path / "sellerclaw-desktop_0.2.0_amd64.deb").write_bytes(b"package")

    made = latest_json.manifest(tmp_path, "0.2.0", URL)

    assert made is not None and list(made["platforms"]) == ["windows-x86_64"]


def test_nothing_signed_is_no_list(tmp_path: Path) -> None:
    assert latest_json.manifest(tmp_path, "0.2.0", URL) is None


def test_refuses_a_file_signed_as_another_version(tmp_path: Path, signed: Sign) -> None:
    signed(tmp_path, "SellerClaw.app.tar.gz", version="0.1.0")

    with pytest.raises(SystemExit, match="signed as version"):
        latest_json.manifest(tmp_path, "0.2.0", URL)


def test_refuses_a_key_that_the_program_does_not_know(tmp_path: Path, signed: Sign) -> None:
    """Whoever installed such a version could never be updated again."""
    signed(tmp_path, "SellerClaw.app.tar.gz", key=b"lost key")

    with pytest.raises(SystemExit, match="another key"):
        latest_json.manifest(tmp_path, "0.2.0", URL)


def test_refuses_a_file_without_its_signature(tmp_path: Path, signed: Sign) -> None:
    signed(tmp_path, "SellerClaw.app.tar.gz")
    (tmp_path / "SellerClaw.app.tar.gz.sig").unlink()

    with pytest.raises(FileNotFoundError):
        latest_json.manifest(tmp_path, "0.2.0", URL)
