"""`macos/disk.sh`: which system disk a program for the Mac asks for."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

DESKTOP = Path(__file__).resolve().parents[2]
ARCH = os.uname().machine

#: One release with its files, as GitHub's API tells about them.
FAKE_GH = f"""#!{sys.executable}
import hashlib, json, os, subprocess, sys
from pathlib import Path

state = Path(os.environ["FAKE_GH"])
assets = json.loads(state.read_text())
if sys.argv[1] == "api":
    releases = [{{"tag_name": "desktop-latest", "assets": list(assets.values())}}]
    question = sys.argv[sys.argv.index("--jq") + 1]
    done = subprocess.run(["jq", "-r", question], input=json.dumps(releases), text=True)
    sys.exit(done.returncode)
assert sys.argv[1:4] == ["release", "upload", "desktop-latest"], sys.argv
files = [Path(file) for file in sys.argv[4:] if file != "--clobber"]
assert "--clobber" in sys.argv or not {{file.name for file in files}} & set(assets), "it is there"
for file in files:
    whole = not os.environ.get("BREAKS_OFF")
    data = file.read_bytes()
    assets[file.name] = {{
        "name": file.name,
        "browser_download_url": f"https://example.com/{{file.name}}",
        "size": len(data),
        "state": "uploaded" if whole else "starter",
        "digest": "sha256:" + hashlib.sha256(data).hexdigest() if whole else None,
    }}
state.write_text(json.dumps(assets))
sys.exit(0 if whole else 1)
"""

#: No two builds are alike, and each writes down its own disk.
FAKE_BUILD = """#!/bin/sh
here=$(cd "$(dirname "$0")" && pwd)
name=sellerclaw-engine-mac-$(cat "$here/VERSION")-$(uname -m).qcow2
echo built >>"$here/builds"
wc -l <"$here/builds" >"$1/$name"
echo licences >"$1/$name.txt"
echo '{ "url": "of this tree", "sha256": "of this tree" }' >"$here/image-$(uname -m).json"
"""


class Tree:
    """A checkout with nothing but what the script looks at."""

    def __init__(self, folder: Path) -> None:
        self.folder = folder
        self.lima = folder / "engine" / "lima"
        self.lima.mkdir(parents=True)
        (folder / "packaging" / "macos").mkdir(parents=True)
        for name in ("macos/disk.sh", "publish.py", "latest_json.py", "version.py"):
            shutil.copy(DESKTOP / "packaging" / name, folder / "packaging" / name)
        self.version("1")
        script(self.lima / "build-image.sh", FAKE_BUILD)

    def version(self, number: str) -> None:
        (self.lima / "VERSION").write_text(f"{number}\n", encoding="utf-8")

    def builds(self) -> int:
        built = self.lima / "builds"
        return len(built.read_text(encoding="utf-8").splitlines()) if built.exists() else 0

    def pin(self, *how: str) -> dict[str, object]:
        out = self.folder / "out"
        subprocess.run([self.folder / "packaging" / "macos" / "disk.sh", out, *how], check=True)
        handed_on = json.loads((out / f"image-{ARCH}.json").read_text(encoding="utf-8"))
        assert handed_on == json.loads((self.lima / f"image-{ARCH}.json").read_text(encoding="utf-8"))
        return handed_on


def script(path: Path, text: str) -> None:
    path.write_text(text, encoding="utf-8")
    path.chmod(0o755)


@pytest.fixture
def released(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    tools = tmp_path / "bin"
    tools.mkdir()
    script(tools / "gh", FAKE_GH)
    state = tmp_path / "assets.json"
    state.write_text("{}", encoding="utf-8")
    monkeypatch.setenv("PATH", str(tools), prepend=":")
    monkeypatch.setenv("FAKE_GH", str(state))
    return state


@pytest.fixture
def tree(tmp_path: Path) -> Tree:
    return Tree(tmp_path / "tree")


def test_every_release_with_one_version_names_the_disk_of_the_first(released: Path, tree: Tree) -> None:
    first = tree.pin("publish")
    assert first["url"] == f"https://example.com/sellerclaw-engine-mac-1-{ARCH}.qcow2"
    assert len(str(first["sha256"])) == 64
    # The next release starts from a tree with another pin in it.
    (tree.lima / f"image-{ARCH}.json").write_text("{}", encoding="utf-8")
    assert tree.pin("publish") == first
    assert tree.pin() == first
    assert tree.builds() == 1

    tree.version("2")
    assert tree.pin("publish") != first
    assert tree.builds() == 2
    assert f"sellerclaw-engine-mac-1-{ARCH}.qcow2" in json.loads(released.read_text(encoding="utf-8"))


def test_nothing_is_published_without_being_asked(released: Path, tree: Tree) -> None:
    assert tree.pin()["url"] == "of this tree"
    assert released.read_text(encoding="utf-8") == "{}"


def test_a_broken_upload_is_not_taken_for_a_disk(
    released: Path, tree: Tree, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("BREAKS_OFF", "1")
    with pytest.raises(subprocess.CalledProcessError):
        tree.pin("publish")
    monkeypatch.delenv("BREAKS_OFF")
    assert len(str(tree.pin("publish")["sha256"])) == 64
