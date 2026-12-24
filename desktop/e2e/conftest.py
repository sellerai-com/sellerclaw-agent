from __future__ import annotations

import sys
from pathlib import Path

import pytest

# The scripts here import one another as plain files.
sys.path.insert(0, str(Path(__file__).parent))


@pytest.fixture(autouse=True)
def home_of_its_own(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """The agent's credentials storage also writes `~/.config/sellerclaw/config.toml`, the sign-in of
    the command on the developer's own computer."""
    monkeypatch.setenv("HOME", str(tmp_path))
