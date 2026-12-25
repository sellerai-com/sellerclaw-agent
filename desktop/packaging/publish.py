"""Puts a built version where people and programs download it from. The order is the point: a list is
never out before the files it names.

    GH_TOKEN=… GH_REPO=owner/repo python3 packaging/publish.py --tag desktop-v0.2.0 --files DIR

DIR holds what the systems' builds made; a system that is not there is not published. A version stays
for ever at its own release `desktop-vX.Y.Z`. The rolling releases keep their address and only change
their files:

    desktop-latest  the last stable version under fixed names, and `latest.json` for its updates
    desktop-beta    the same for pre-releases, which sign in on staging
    desktop-apt     the apt repository, stable versions only

The two channels never mix: a program that changed over would look for its owner's account in the
other cloud.

Safe to run again after a failure.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

import latest_json
import version

LINUX = Path(__file__).resolve().parent / "linux"
#: The end of a file's name, and the name under which its last version is always found.
FIXED_NAMES = {
    ".dmg": "SellerClaw.dmg",
    "-setup.exe": "SellerClaw-Setup.exe",
    ".deb": "SellerClaw.deb",
}
ROLLING = {
    "desktop-latest": "SellerClaw for Mac, Windows and Linux",
    "desktop-beta": "SellerClaw for Mac, Windows and Linux, beta",
    "desktop-apt": "SellerClaw's apt repository",
}

#: Between two looks for a release that another job has just made.
LISTED_LATE_S = 2.0

STABLE = "Built from this tag."
BETA = """For testers: this version signs in on staging-app.sellerclaw.ai, not on app.sellerclaw.ai.

Until the program is signed, macOS and Windows warn about it:

- **macOS**: open it, close the warning, then System Settings → Privacy & Security → Open Anyway.
- **Windows**: More info → Run anyway.

It does not update itself either: a newer beta is downloaded and installed over the old one."""


def gh(*args: str | Path) -> None:
    subprocess.run(["gh", *map(str, args)], check=True)


def said(*args: str) -> str:
    return subprocess.run(["gh", *args], check=True, stdout=subprocess.PIPE, text=True).stdout


def exists(tag: str) -> bool:
    """Whether the release is there. A failed question is an error and not a no."""
    return tag in said("api", "--paginate", "repos/{owner}/{repo}/releases", "--jq", ".[].tag_name").split()


def rolling(tag: str) -> str:
    """The rolling release, made on its first use. Its tag is never moved or deleted: a release that
    loses its tag becomes a draft, and the downloads stop."""
    if not exists(tag):
        notes = "Always the last version, under the same addresses. Versions: the desktop-v releases."
        try:
            gh("release", "create", tag, "--title", ROLLING[tag], "--notes", notes, "--prerelease", "--latest=false")
        except subprocess.CalledProcessError:
            # Another job of the same run was faster, and GitHub lists its release a moment later.
            if not any(exists(tag) or time.sleep(LISTED_LATE_S) for _ in range(10)):
                raise
    return tag


def upload(tag: str, *files: Path) -> None:
    gh("release", "upload", tag, *files, "--clobber")


def versions(prerelease: bool) -> list[str]:
    refs = said("api", "--paginate", "repos/{owner}/{repo}/releases", "--jq", ".[].tag_name").split()
    return [ref for ref in refs if ref.startswith("desktop-v") and ("-beta." in ref) == prerelease]


def newest(tag: str, prerelease: bool) -> bool:
    """Whether no newer version of the same kind is out. A build of an old tag may be run again."""

    def order(ref: str) -> list[int]:
        return [int(part) for part in ref.removeprefix("desktop-v").replace("-beta", "").split(".")]

    return all(order(ref) <= order(tag) for ref in versions(prerelease))


def publish(tag: str, files: Path) -> None:
    number, prerelease, deb_version = version.parse(tag)
    repo = os.environ["GH_REPO"]
    manifest = latest_json.write(files, number, f"https://github.com/{repo}/releases/download/{tag}")
    built = sorted(path for path in files.iterdir() if path != manifest)
    if not built:
        raise SystemExit(f"nothing to publish in {files}")

    # `--latest=false`: the repository's "latest" release is the agent's.
    if not exists(tag):
        kind = ["--prerelease"] if prerelease else []
        title, notes = f"SellerClaw {number} for Mac, Windows and Linux", BETA if prerelease else STABLE
        gh("release", "create", tag, "--verify-tag", "--latest=false", *kind, "--title", title, "--notes", notes)
    upload(tag, *built)

    if not newest(tag, prerelease):
        print(f"{tag} is not the newest version: only its own release was changed")
        return
    channel = rolling("desktop-beta" if prerelease else "desktop-latest")
    with tempfile.TemporaryDirectory() as folder:
        named = []
        for ending, name in FIXED_NAMES.items():
            for file in built:
                if file.name.endswith(ending):
                    named.append(Path(shutil.copy(file, Path(folder) / name)))
        upload(channel, *named)
    if manifest:
        upload(channel, manifest)
    packages = [file for file in built if file.suffix == ".deb"]
    if packages and not prerelease and (LINUX / "sellerclaw.asc").is_file():
        publish_apt(packages[0], deb_version)


def publish_apt(package: Path, deb_version: str) -> None:
    """Between the last two uploads apt sees a list that does not fit and keeps the old one."""
    with tempfile.TemporaryDirectory() as folder:
        ours = Path(shutil.copy(package, Path(folder) / f"sellerclaw_{deb_version}_amd64.deb"))
        subprocess.run([LINUX / "apt-repo.sh", folder], check=True)
        tag = rolling("desktop-apt")
        for file in (ours, Path(folder) / "Packages.gz", Path(folder) / "InRelease"):
            upload(tag, file)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--files", type=Path, required=True)
    options = parser.parse_args()
    publish(options.tag, options.files)


if __name__ == "__main__":
    main()
