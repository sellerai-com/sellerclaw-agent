from __future__ import annotations

import base64
import json
import sys
from collections.abc import Callable
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import latest_json  # noqa: E402

OUR_KEY = b"our key!"


def _minisign(comment: str, algorithm: bytes, key: bytes, rest: str = "") -> str:
    line = base64.b64encode(algorithm + key + bytes(32)).decode()
    return base64.b64encode(f"untrusted comment: {comment}\n{line}\n{rest}".encode()).decode()


@pytest.fixture
def signed(tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch) -> Callable[..., str]:
    """Makes a file and a signature in the form `tauri build` leaves beside it."""
    config = tmp_path_factory.mktemp("config") / "tauri.conf.json"
    pubkey = _minisign("minisign public key: 0", b"Ed", OUR_KEY)
    config.write_text(json.dumps({"plugins": {"updater": {"pubkey": pubkey}}}), encoding="utf-8")
    monkeypatch.setattr(latest_json, "CONFIG", config)

    def sign(folder: Path, name: str, version: str = "0.2.0", key: bytes = OUR_KEY) -> str:
        comment = f"trusted comment: timestamp:1798112750\tfile:{name}\tversion:{version}"
        text = _minisign("signature from tauri secret key", b"ED", key, f"{comment}\n6VVf\n")
        (folder / name).write_bytes(b"program")
        (folder / f"{name}.sig").write_text(text + "\n", encoding="ascii")
        return text

    return sign
