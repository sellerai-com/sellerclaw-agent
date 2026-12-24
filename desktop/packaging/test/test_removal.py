"""What the packages of Linux and Windows expect of the program when it is removed. The program is
written in another language, so nothing else would notice that one side has changed."""

from __future__ import annotations

import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PROGRAM = "\n".join(path.read_text(encoding="utf-8") for path in sorted((ROOT / "src-tauri/src").glob("*.rs")))
HOOKS = (ROOT / "packaging/windows/hooks.nsh").read_text(encoding="utf-8")
#: As Tauri calls them and as Windows numbers them.
LANGUAGES = {
    "English": 1033,
    "German": 1031,
    "Spanish": 1034,
    "French": 1036,
    "PortugueseBR": 1046,
    "Russian": 1049,
    "SimpChinese": 2052,
}


def test_the_package_waits_longer_than_the_program_takes_to_leave() -> None:
    leaves = re.search(r"LEAVE_WITHIN: Duration = Duration::from_secs\((\d+)\)", PROGRAM)
    waits = re.search(r"seq (\d+)", (ROOT / "packaging/linux/prerm").read_text(encoding="utf-8"))
    assert leaves and waits
    assert int(waits[1]) > int(leaves[1])


def test_the_program_knows_what_the_uninstaller_asks_of_it() -> None:
    asked = set(re.findall(r"--[a-z]+(?:-[a-z]+)*", "".join(re.findall(r'StrCpy \$1 "(.+)"', HOOKS))))
    assert asked == {"--uninstall", "--delete-data"}
    assert not {argument for argument in asked if f'"{argument}"' not in PROGRAM}


def test_the_uninstaller_speaks_every_language_of_the_installer() -> None:
    config = json.loads((ROOT / "src-tauri/tauri.windows.conf.json").read_text(encoding="utf-8"))
    numbers = [str(LANGUAGES[name]) for name in config["bundle"]["windows"]["nsis"]["languages"]]
    used = set(re.findall(r"\$\((agent\w+)\)", HOOKS))
    assert used
    for name in used:
        assert re.findall(rf"LangString {name} (\d+) ", HOOKS) == numbers
