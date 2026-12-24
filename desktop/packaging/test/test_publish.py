from __future__ import annotations

import json
import subprocess
import sys
from collections.abc import Callable
from pathlib import Path

import publish
import pytest

#: Keeps releases in a file and writes down what it was asked to do.
FAKE_GH = f"""#!{sys.executable}
import json, os, sys
from pathlib import Path

state = Path(os.environ["FAKE_GH"])
releases = json.loads(state.read_text())
command, rest = sys.argv[1:3], sys.argv[3:]
if command[0] == "api":
    print("\\n".join(releases))
elif command == ["release", "create"]:
    assert rest[0] not in releases and "--latest=false" in rest
    releases[rest[0]] = {{"prerelease": "--prerelease" in rest, "files": []}}
elif command == ["release", "upload"]:
    assert rest[-1] == "--clobber"
    names = [Path(file).name for file in rest[1:-1]]
    assert all(Path(file).stat().st_size for file in rest[1:-1])
    releases[rest[0]]["files"] += names
    with state.with_suffix(".log").open("a") as log:
        log.write(f"{{rest[0]}}: {{' '.join(names)}}\\n")
else:
    sys.exit(f"unexpected: {{sys.argv}}")
state.write_text(json.dumps(releases))
"""


Build = Callable[..., Path]


class GitHub:
    def __init__(self, folder: Path) -> None:
        self.state = folder / "releases.json"
        self.state.write_text("{}", encoding="utf-8")

    @property
    def releases(self) -> dict[str, dict[str, object]]:
        return json.loads(self.state.read_text(encoding="utf-8"))

    def uploads(self) -> list[str]:
        """Every upload so far, forgotten after this."""
        log = self.state.with_suffix(".log")
        lines = log.read_text(encoding="utf-8").splitlines() if log.exists() else []
        log.unlink(missing_ok=True)
        return lines


@pytest.fixture
def github(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> GitHub:
    tools = tmp_path / "bin"
    tools.mkdir()
    (tools / "gh").write_text(FAKE_GH, encoding="utf-8")
    (tools / "gh").chmod(0o755)
    here = GitHub(tmp_path)
    monkeypatch.setenv("PATH", str(tools), prepend=":")
    monkeypatch.setenv("FAKE_GH", str(here.state))
    monkeypatch.setenv("GH_REPO", "owner/repo")
    return here


@pytest.fixture
def built(tmp_path: Path, signed: Callable[..., str]) -> Build:
    """What the systems' builds of a version leave, in a folder of its own."""

    def build(version: str, *, signed_systems: bool = True) -> Path:
        folder = tmp_path / version
        folder.mkdir()
        (folder / f"sellerclaw-desktop_{version.replace('-', '.')}_amd64.deb").write_bytes(b"package")
        if signed_systems:
            (folder / f"SellerClaw_{version}_universal.dmg").write_bytes(b"image")
            signed(folder, "SellerClaw.app.tar.gz", version)
            signed(folder, f"SellerClaw_{version}_x64-setup.exe", version)
        return folder

    return build


def test_a_list_goes_out_after_the_files_it_names(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.2.0", built("0.2.0"))

    assert github.uploads() == [
        "desktop-v0.2.0: SellerClaw.app.tar.gz SellerClaw.app.tar.gz.sig SellerClaw_0.2.0_universal.dmg "
        "SellerClaw_0.2.0_x64-setup.exe SellerClaw_0.2.0_x64-setup.exe.sig sellerclaw-desktop_0.2.0_amd64.deb",
        "desktop-latest: SellerClaw.dmg SellerClaw-Setup.exe SellerClaw.deb",
        "desktop-latest: latest.json",
    ]
    assert github.releases["desktop-v0.2.0"]["prerelease"] is False


def test_a_beta_never_reaches_the_stable_addresses(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.3.0-beta.1", built("0.3.0-beta.1"))

    assert set(github.releases) == {"desktop-v0.3.0-beta.1", "desktop-beta"}
    assert github.releases["desktop-v0.3.0-beta.1"]["prerelease"] is True


def test_the_stable_version_ends_the_beta(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.3.0-beta.1", built("0.3.0-beta.1"))
    github.uploads()

    publish.publish("desktop-v0.3.0", built("0.3.0"))

    assert github.uploads()[-2:] == ["desktop-latest: latest.json", "desktop-beta: latest.json"]


def test_linux_alone_has_no_list_of_updates(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.2.0", built("0.2.0", signed_systems=False))

    assert github.uploads() == [
        "desktop-v0.2.0: sellerclaw-desktop_0.2.0_amd64.deb",
        "desktop-latest: SellerClaw.deb",
    ]


def test_an_old_version_built_again_stays_at_its_own_release(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.10.0", built("0.10.0"))
    github.uploads()

    publish.publish("desktop-v0.9.0", built("0.9.0"))

    assert [line.split(":")[0] for line in github.uploads()] == ["desktop-v0.9.0"]


def test_a_second_run_changes_the_same_releases(github: GitHub, built: Build) -> None:
    files = built("0.2.0")
    publish.publish("desktop-v0.2.0", files)
    first = github.uploads()

    publish.publish("desktop-v0.2.0", files)

    assert github.uploads() == first


@pytest.fixture
def apt_key(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Stand-ins for the key and for `apt-repo.sh`, which `apt.sh` proves with a real apt."""
    linux = tmp_path / "linux"
    linux.mkdir()
    (linux / "sellerclaw.asc").write_text("key", encoding="utf-8")
    script = linux / "apt-repo.sh"
    script.write_text('#!/bin/sh\ncd "$1" && echo list >Packages.gz && echo signed >InRelease\n', encoding="utf-8")
    script.chmod(0o755)
    monkeypatch.setattr(publish, "LINUX", linux)


@pytest.mark.usefixtures("apt_key")
def test_the_apt_repository_comes_last_and_in_its_order(github: GitHub, built: Build) -> None:
    publish.publish("desktop-v0.2.0", built("0.2.0"))

    assert github.uploads()[-3:] == [
        "desktop-apt: sellerclaw-desktop_0.2.0_amd64.deb",
        "desktop-apt: Packages.gz",
        "desktop-apt: InRelease",
    ]


@pytest.mark.usefixtures("apt_key")
def test_betas_fill_the_apt_repository_until_a_stable_version_is_out(github: GitHub, built: Build) -> None:
    """The package of a beta names the repository, and apt fails on one that is not there."""

    def package(version: str) -> str:
        publish.publish(f"desktop-v{version}", built(version))
        return next((line for line in github.uploads() if line.startswith("desktop-apt: s")), "")

    assert package("0.2.0-beta.1") == "desktop-apt: sellerclaw-desktop_0.2.0~beta.1_amd64.deb"
    assert package("0.2.0-beta.2") == "desktop-apt: sellerclaw-desktop_0.2.0~beta.2_amd64.deb"
    assert package("0.2.0") == "desktop-apt: sellerclaw-desktop_0.2.0_amd64.deb"
    assert package("0.3.0-beta.1") == ""


def test_nothing_is_not_a_release(github: GitHub, tmp_path: Path) -> None:
    (tmp_path / "files").mkdir()

    with pytest.raises(SystemExit, match="nothing to publish"):
        publish.publish("desktop-v0.2.0", tmp_path / "files")

    assert github.releases == {}


def test_a_failing_gh_stops_the_release(built: Build, tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    (tmp_path / "gh").write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
    (tmp_path / "gh").chmod(0o755)
    monkeypatch.setenv("PATH", str(tmp_path), prepend=":")
    monkeypatch.setenv("GH_REPO", "owner/repo")

    with pytest.raises(subprocess.CalledProcessError):
        publish.publish("desktop-v0.2.0", built("0.2.0"))
