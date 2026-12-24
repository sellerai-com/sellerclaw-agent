from __future__ import annotations

from collections.abc import Iterator
from pathlib import Path

import pytest


@pytest.fixture(autouse=True)
def home_of_its_own(tmp_path: Path) -> Iterator[None]:
    """The agent's credentials storage also writes ``~/.config/sellerclaw/config.toml``, the sign-in
    of the ``sellerclaw`` command on the developer's own computer.

    Not the test's own ``monkeypatch``: a test that undoes that one would write there again."""
    with pytest.MonkeyPatch.context() as home:
        home.setenv("HOME", str(tmp_path))
        yield
