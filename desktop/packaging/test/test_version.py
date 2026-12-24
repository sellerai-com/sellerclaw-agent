from __future__ import annotations

import subprocess
from pathlib import Path

import pytest
import version

CARGO_TOML = """[workspace]
members = ["core", "src-tauri"]

[workspace.package]
version = "0.1.0"
edition = "2024"

[workspace.dependencies]
serde = { version = "1" }
"""
CARGO_LOCK = """[[package]]
name = "sellerclaw-desktop"
version = "0.1.0"
dependencies = []

[[package]]
name = "sellerclaw-desktop-core"
version = "0.1.0"

[[package]]
name = "serde"
version = "0.1.0"
"""


@pytest.mark.parametrize(
    ("tag", "expected"),
    [
        pytest.param("desktop-v1.20.3", ("1.20.3", False, "1.20.3"), id="stable"),
        pytest.param("desktop-v0.2.0-beta.11", ("0.2.0-beta.11", True, "0.2.0~beta.11"), id="beta"),
    ],
)
def test_reads_the_version_from_the_tag(tag: str, expected: tuple[str, bool, str]) -> None:
    assert version.parse(tag) == expected


@pytest.mark.parametrize(
    "tag",
    [
        pytest.param("v1.2.3", id="the agent's tag"),
        pytest.param("desktop-latest", id="a rolling release"),
        pytest.param("desktop-v1.2", id="two numbers"),
        pytest.param("desktop-v1.2.3-rc.1", id="another pre-release"),
        pytest.param("desktop-v01.2.3", id="a leading zero"),
        pytest.param("desktop-v1.2.3\nprerelease=false", id="a second line"),
    ],
)
def test_refuses_any_other_tag(tag: str) -> None:
    with pytest.raises(SystemExit, match="is not desktop-v"):
        version.parse(tag)


def test_changes_our_version_and_nothing_else(tmp_path: Path) -> None:
    (tmp_path / "Cargo.toml").write_text(CARGO_TOML, encoding="utf-8")
    (tmp_path / "Cargo.lock").write_text(CARGO_LOCK, encoding="utf-8")

    version.stamp(tmp_path, "0.2.0-beta.1")

    old, new = 'version = "0.1.0"', 'version = "0.2.0-beta.1"'
    assert (tmp_path / "Cargo.toml").read_text(encoding="utf-8") == CARGO_TOML.replace(old, new)
    assert (tmp_path / "Cargo.lock").read_text(encoding="utf-8") == CARGO_LOCK.replace(old, new, 2)


def test_dpkg_puts_the_beta_before_its_release() -> None:
    _, _, beta = version.parse("desktop-v0.2.0-beta.1")
    try:
        done = subprocess.run(["dpkg", "--compare-versions", beta, "lt", "0.2.0"], check=False)
    except FileNotFoundError:
        pytest.skip("no dpkg on this system")
    assert done.returncode == 0
