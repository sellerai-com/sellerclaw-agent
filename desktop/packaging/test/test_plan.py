from __future__ import annotations

import json
from pathlib import Path

import plan
import pytest

APPLE = dict.fromkeys(plan.NEEDS["mac"], "x")
AZURE = dict.fromkeys(plan.NEEDS["windows"], "x")
UPDATER = dict.fromkeys(plan.UPDATER, "x")
APT = dict.fromkeys(plan.NEEDS["apt"], "x")


def tree(root: Path, *, updater_key: str = "dW50cnVzdGVk", apt_key: bool = False) -> Path:
    config = {"plugins": {"updater": {"pubkey": updater_key}}}
    (root / "src-tauri").mkdir()
    (root / "src-tauri/tauri.conf.json").write_text(json.dumps(config), encoding="utf-8")
    (root / "packaging/linux").mkdir(parents=True)
    if apt_key:
        (root / "packaging/linux/sellerclaw.asc").write_text("key", encoding="utf-8")
    return root


@pytest.mark.parametrize(
    ("env", "apt_key", "expected"),
    [
        pytest.param({}, False, {"mac": False, "windows": False, "apt": False}, id="nothing yet"),
        pytest.param(APT, True, {"mac": False, "windows": False, "apt": True}, id="linux only"),
        pytest.param(UPDATER | APPLE, False, {"mac": True, "windows": False, "apt": False}, id="mac before windows"),
        pytest.param(UPDATER | APPLE | AZURE | APT, True, {"mac": True, "windows": True, "apt": True}, id="all"),
    ],
)
def test_publishes_what_can_be_signed(
    tmp_path: Path, env: dict[str, str], apt_key: bool, expected: dict[str, bool]
) -> None:
    ready, _ = plan.decide(env, tree(tmp_path, apt_key=apt_key))

    assert ready == expected


@pytest.mark.parametrize(
    ("env", "updater_key", "apt_key", "message"),
    [
        pytest.param(UPDATER | {"APPLE_API_KEY": "x"}, "dW50", False, "APPLE_CERTIFICATE", id="half of Apple"),
        pytest.param(AZURE, "dW50", False, "TAURI_SIGNING_PRIVATE_KEY", id="nothing to sign the updates with"),
        pytest.param(UPDATER | AZURE, "REPLACE_WITH_IT", False, "public key", id="programs could not update"),
        pytest.param(APT, "dW50", False, "sellerclaw.asc", id="the public half is missing"),
        pytest.param({}, "dW50", True, "APT_GPG_PRIVATE_KEY", id="the secret half is missing"),
    ],
)
def test_stops_at_half_a_setup(
    tmp_path: Path, env: dict[str, str], updater_key: str, apt_key: bool, message: str
) -> None:
    root = tree(tmp_path, updater_key=updater_key, apt_key=apt_key)

    with pytest.raises(SystemExit, match=message):
        plan.decide(env, root)
