"""START / RESTART / UPDATE_MANIFEST fetch the manifest first; a network blip is retried.

The cloud sends START once, right after this computer connects. Live on staging (14.11.2026) one
fetch timed out on a flaky network, the START failed with an empty reason and the agent stayed
stopped until the owner pressed Start.
"""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID, uuid4

import pytest
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.exceptions import CloudAuthError, CloudConnectionError
from sellerclaw_agent.server import edge_commands
from sellerclaw_agent.server.edge_commands import _execute_remote_command

pytestmark = pytest.mark.unit

_MAPPING: dict[str, Any] = {"user_id": "00000000-0000-0000-0000-000000000001"}
_USER = UUID("00000000-0000-0000-0000-000000000001")
_OTHER_USER = UUID("00000000-0000-0000-0000-000000000002")


@pytest.fixture(autouse=True)
def _no_waiting(monkeypatch: pytest.MonkeyPatch) -> None:
    async def _instant(_seconds: float) -> None:
        return None

    monkeypatch.setattr(edge_commands.asyncio, "sleep", _instant)
    monkeypatch.setattr(edge_commands, "bundle_manifest_from_mapping", lambda _mapping: MagicMock(name="manifest"))
    monkeypatch.setattr(edge_commands, "get_post_connect_restore", lambda: None)


@pytest.fixture()
def sign_in(tmp_path: Path) -> Callable[[UUID | None], None]:
    """Sign in on this computer as this user with a new token; None signs out."""
    storage = CredentialsStorage(tmp_path)

    def change(user_id: UUID | None) -> None:
        if user_id is None:
            storage.clear()
        else:
            storage.save(
                user_id=user_id,
                user_email="u@example.com",
                user_name="User",
                agent_token=f"sca_{uuid4().hex}",
                connected_at="2026-12-24T00:00:00Z",
            )

    return change


async def _run(tmp_path: Path, cmd_type: str, fetch: AsyncMock) -> tuple[tuple[str, str | None], MagicMock]:
    client = MagicMock()
    client.fetch_edge_manifest = fetch
    container_mgr = MagicMock()
    for method in ("start", "restart", "update_manifest"):
        getattr(container_mgr, method).return_value = ("completed", None)
    executor = ThreadPoolExecutor(1, thread_name_prefix="edge_manifest_retry")
    try:
        result = await _execute_remote_command(
            loop=asyncio.get_running_loop(),
            executor=executor,
            cmd_type=cmd_type,
            client=client,
            data_dir=tmp_path,
            container_mgr=container_mgr,
        )
    finally:
        executor.shutdown(wait=False, cancel_futures=True)
    return result, container_mgr


@pytest.mark.parametrize("cmd_type", ["start", "restart", "update_manifest"])
@pytest.mark.parametrize(
    "answers",
    [
        pytest.param([_MAPPING], id="first-try"),
        pytest.param([CloudConnectionError(""), _MAPPING], id="after-a-timeout"),
        pytest.param([CloudConnectionError("reset"), CloudConnectionError(""), _MAPPING], id="on-the-last-try"),
    ],
)
async def test_a_blip_does_not_stop_the_command(tmp_path: Path, cmd_type: str, answers: list[Any]) -> None:
    fetch = AsyncMock(side_effect=answers)

    (outcome, error), container_mgr = await _run(tmp_path, cmd_type, fetch)

    assert (outcome, error) == ("completed", None)
    assert fetch.await_count == len(answers)
    getattr(container_mgr, cmd_type).assert_called_once()
    # Every try is short, so all of them still answer the cloud within its minute.
    assert all(call.kwargs["timeout"].connect == 5.0 for call in fetch.await_args_list)


@pytest.mark.parametrize(
    ("answers", "tries", "reason"),
    [
        pytest.param(
            [CloudConnectionError("")] * 3,
            3,
            "Could not reach SellerClaw to load the agent's settings.",
            id="cloud-unreachable-says-so",
        ),
        pytest.param([CloudConnectionError("502 bad gateway")] * 3, 3, "502 bad gateway", id="keeps-the-cloud-reason"),
        pytest.param([CloudAuthError("Invalid bearer token", status_code=401)], 1, "Invalid bearer token", id="revoked-token-not-retried"),
    ],
)
async def test_a_manifest_that_never_comes_fails_with_a_reason(
    tmp_path: Path, answers: list[Exception], tries: int, reason: str
) -> None:
    fetch = AsyncMock(side_effect=answers)

    (outcome, error), container_mgr = await _run(tmp_path, "start", fetch)

    assert (outcome, error) == ("failed", reason)
    assert fetch.await_count == tries
    container_mgr.start.assert_not_called()


@pytest.mark.parametrize("cmd_type", ["start", "restart", "update_manifest"])
@pytest.mark.parametrize("signed_in_after", [None, _OTHER_USER], ids=["signed-out", "somebody-else"])
async def test_a_command_of_the_previous_account_is_dropped(
    tmp_path: Path, sign_in: Callable[[UUID | None], None], cmd_type: str, signed_in_after: UUID | None
) -> None:
    """Its settings arrive after the sign-out stopped OpenClaw: they must not start it again."""
    sign_in(_USER)

    async def account_changes_meanwhile(**_kwargs: Any) -> dict[str, Any]:
        sign_in(signed_in_after)
        return _MAPPING

    (outcome, error), container_mgr = await _run(tmp_path, cmd_type, AsyncMock(side_effect=account_changes_meanwhile))

    assert (outcome, error) == ("failed", "The account signed in on this machine changed.")
    getattr(container_mgr, cmd_type).assert_not_called()
    assert not (tmp_path / "manifest.json").exists()


async def test_an_account_change_during_the_restore_drops_the_start(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, sign_in: Callable[[UUID | None], None]
) -> None:
    sign_in(_USER)
    restore = MagicMock()
    restore.wait = AsyncMock(side_effect=lambda: sign_in(_OTHER_USER))
    monkeypatch.setattr(edge_commands, "get_post_connect_restore", lambda: restore)

    (outcome, _error), container_mgr = await _run(tmp_path, "start", AsyncMock(return_value=_MAPPING))

    assert outcome == "failed"
    container_mgr.start.assert_not_called()


async def test_a_new_token_of_the_same_account_does_not_drop_the_start(
    tmp_path: Path, sign_in: Callable[[UUID | None], None]
) -> None:
    sign_in(_USER)

    async def signs_in_again(**_kwargs: Any) -> dict[str, Any]:
        sign_in(_USER)
        return _MAPPING

    (outcome, _error), container_mgr = await _run(tmp_path, "start", AsyncMock(side_effect=signs_in_again))

    assert outcome == "completed"
    container_mgr.start.assert_called_once()
