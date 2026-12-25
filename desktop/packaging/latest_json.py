"""Writes `latest.json`, which the program on macOS and Windows asks for its own updates.

    python3 packaging/latest_json.py --version 0.2.0 --files DIR --url https://…/download/desktop-v0.2.0

Lists every system whose signed file lies in DIR and no other: the updater reads the whole list before
it looks at its own line, so a line without a file would stop the updates of everybody. A beta may be
unsigned, and then it is not in the list; an unsigned stable version is a mistake.
"""

from __future__ import annotations

import argparse
import base64
import json
from datetime import UTC, datetime
from pathlib import Path
from urllib.parse import quote

#: Built into every program: the key it checks its updates with.
CONFIG = Path(__file__).resolve().parent.parent / "src-tauri/tauri.conf.json"
#: The end of a file's name and the systems it is for. The updater knows no "universal".
SYSTEMS = {
    ".app.tar.gz": ("darwin-aarch64", "darwin-x86_64"),
    "_x64-setup.exe": ("windows-x86_64",),
}


def key_id(text: str) -> bytes:
    """Of a public key or a signature: both are minisign files in base64, and name their key alike."""
    return base64.b64decode(base64.b64decode(text).decode().splitlines()[1])[2:10]


def signature(file: Path, version: str) -> str:
    """The signature beside the file, if a program told about `version` would believe it."""
    text = file.with_name(f"{file.name}.sig").read_text(encoding="ascii").strip()
    # The build only warns about this, and nobody who installed such a version could be updated again.
    if key_id(text) != key_id(json.loads(CONFIG.read_text(encoding="utf-8"))["plugins"]["updater"]["pubkey"]):
        raise SystemExit(f"{file.name} is signed with another key than the one in {CONFIG.name}")
    comment = next(
        line for line in base64.b64decode(text).decode().splitlines() if line.startswith("trusted comment: ")
    )
    signed = [part[len("version:") :] for part in comment.split("\t") if part.startswith("version:")]
    if signed != [version]:
        raise SystemExit(f"{file.name} is signed as version {signed}, and this is {version}")
    return text


def manifest(files: Path, version: str, url: str) -> dict[str, object] | None:
    platforms = {}
    for ending, systems in SYSTEMS.items():
        found = sorted(files.glob(f"*{ending}"))
        if "-beta." in version:
            found = [file for file in found if file.with_name(f"{file.name}.sig").exists()]
        if len(found) > 1:
            raise SystemExit(f"more than one file for {systems}: {[file.name for file in found]}")
        for file in found:
            entry = {"url": f"{url.rstrip('/')}/{quote(file.name)}", "signature": signature(file, version)}
            platforms |= dict.fromkeys(systems, entry)
    if not platforms:
        return None
    now = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
    return {"version": version, "pub_date": now, "platforms": platforms}


def write(files: Path, version: str, url: str) -> Path | None:
    made = manifest(files, version, url)
    if made is None:
        return None
    path = files / "latest.json"
    path.write_text(json.dumps(made, indent=2) + "\n", encoding="utf-8")
    return path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--version", required=True)
    parser.add_argument("--files", type=Path, required=True)
    parser.add_argument("--url", required=True, help="where the files of this version are downloaded from")
    options = parser.parse_args()
    path = write(options.files, options.version, options.url)
    print(path.read_text(encoding="utf-8") if path else "no signed program for macOS or Windows: no latest.json")


if __name__ == "__main__":
    main()
