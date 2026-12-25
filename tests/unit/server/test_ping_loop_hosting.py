"""Ping loop, protocol 10: where the agent runs, refusals that name the owner's agent, a revoked token."""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import pytest
from sellerclaw_agent.cloud.cron_standby import CronStandby
from sellerclaw_agent.cloud.exceptions import (
    CloudAgentMoveInProgressError,
    CloudAgentRunsInCloudError,
    CloudAgentRunsOnComputerError,
    CloudAuthError,
    CloudConnectionAlreadyActiveError,
    CloudConnectionError,
)
from sellerclaw_agent.server.edge_commands import CommandResultStore, CompletedRemoteCommand, RemoteCommandWork
from sellerclaw_agent.server.event_feed import EventFeed, install_event_feed
from sellerclaw_agent.server.ping_loop import AGENT_PROTOCOL_VERSION, HAND_OVER_RETRY_S, run_edge_ping_loop
from sellerclaw_agent.server.runtime_registry import EdgeRuntimeRegistry

pytestmark = pytest.mark.unit

_INSTANCE = UUID("cccccccc-cccc-4ccc-8ccc-cccccccccccc")


class _NoPlugin:
    async def post_cron_standby_json(self, *, standby: bool) -> tuple[bool, dict[str, Any]]:
        return True, {"ok": True}


@dataclass
class _FakeRestore:
    """Records what the ping loop asked of the post-connect restore."""

    started: list[dict[str, Any]] = field(default_factory=list)

    def maybe_start(self, *, token: str | None, openclaw_status: str) -> bool:
        self.started.append({"token": token, "openclaw_status": openclaw_status})
        return True


@dataclass
class _Loop:
    registry: EdgeRuntimeRegistry
    container_mgr: MagicMock
    session_storage: MagicMock
    creds_storage: MagicMock


async def _run_loop(
    *,
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    client: MagicMock,
    openclaw_status: str = "stopped",
    session: Any = None,
    sessions: list[Any] | None = None,
    credentials: MagicMock | None = None,
    restore: _FakeRestore | None = None,
    result_store: CommandResultStore | None = None,
    sleeps: list[float] | None = None,
    on_sleep: Callable[[_Loop], bool] | None = None,
) -> _Loop:
    """One round of the loop; ``on_sleep`` sees each pause and answers whether to go on."""
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.delenv("AGENT_API_KEY", raising=False)
    stop = asyncio.Event()
    executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="test_supervisor")
    registry = EdgeRuntimeRegistry()

    session_storage = MagicMock()
    session_storage.load = MagicMock(return_value=session, side_effect=sessions)
    creds_storage = MagicMock()
    creds_storage.load = credentials or MagicMock(return_value=MagicMock(agent_token="sca_test_token"))
    container_mgr = MagicMock()
    container_mgr.probe_openclaw_status = MagicMock(return_value=(openclaw_status, None))
    container_mgr.probe_browser_status = MagicMock(
        return_value=MagicMock(status="stopped", kasmvnc_running=False, chrome_running=False, error=None, pages=())
    )
    container_mgr.stop = MagicMock(return_value=("completed", None))
    activity_reader = MagicMock()
    activity_reader.probe = AsyncMock(return_value=None)

    monkeypatch.setattr("sellerclaw_agent.server.ping_loop.CredentialsStorage", MagicMock(return_value=creds_storage))
    monkeypatch.setattr("sellerclaw_agent.server.ping_loop.EdgeSessionStorage", MagicMock(return_value=session_storage))
    monkeypatch.setattr("sellerclaw_agent.server.ping_loop.SellerClawConnectionClient", MagicMock(return_value=client))
    monkeypatch.setattr(
        "sellerclaw_agent.server.ping_loop.create_supervisor_manager", MagicMock(return_value=container_mgr)
    )
    monkeypatch.setattr(
        "sellerclaw_agent.server.ping_loop.create_agent_activity_reader", MagicMock(return_value=activity_reader)
    )
    monkeypatch.setattr("sellerclaw_agent.server.ping_loop.agent_activity_ping_payload", MagicMock(return_value=None))

    loop = _Loop(
        registry=registry,
        container_mgr=container_mgr,
        session_storage=session_storage,
        creds_storage=creds_storage,
    )

    async def _one_round(_stop: asyncio.Event, seconds: float) -> None:
        if sleeps is not None:
            sleeps.append(seconds)
        if on_sleep is None or not on_sleep(loop):
            stop.set()
        await asyncio.sleep(0)

    monkeypatch.setattr("sellerclaw_agent.server.ping_loop.sleep_until", _one_round)

    await asyncio.wait_for(
        run_edge_ping_loop(
            stop,
            command_queue=asyncio.Queue(maxsize=8),
            result_store=result_store or CommandResultStore(),
            supervisor_executor=executor,
            registry=registry,
            cron_standby=CronStandby(tmp_path, plugin_factory=_NoPlugin),
            post_connect_restore=restore,  # type: ignore[arg-type]
        ),
        timeout=2.0,
    )
    executor.shutdown(wait=False, cancel_futures=True)
    return loop


def _connecting_client() -> MagicMock:
    client = MagicMock()
    client.connect = AsyncMock(return_value=MagicMock(agent_instance_id=_INSTANCE))
    client.ping = AsyncMock(return_value=MagicMock(pending_command=None))
    return client


class _Sess:
    agent_instance_id = _INSTANCE
    protocol_version = AGENT_PROTOCOL_VERSION


@pytest.mark.parametrize(
    ("env", "probe", "expected_runs_on", "expected_status"),
    [
        pytest.param({}, "stopped", "computer", "stopped", id="computer-stopped"),
        pytest.param({}, "starting", "computer", "running", id="computer-coming-up"),
        pytest.param({"FLY_MACHINE_ID": "abc123"}, "running", "cloud", "running", id="cloud-machine-running"),
        pytest.param({"SELLERCLAW_RUNS_ON": "cloud"}, "error", "cloud", None, id="cloud-status-unknown"),
    ],
)
async def test_connect_says_where_it_runs_and_whether_openclaw_is_up(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    env: dict[str, str],
    probe: str,
    expected_runs_on: str,
    expected_status: str | None,
) -> None:
    monkeypatch.delenv("FLY_MACHINE_ID", raising=False)
    monkeypatch.delenv("SELLERCLAW_RUNS_ON", raising=False)
    for key, value in env.items():
        monkeypatch.setenv(key, value)
    client = _connecting_client()

    await _run_loop(monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, openclaw_status=probe)

    client.connect.assert_awaited_once()
    assert client.connect.await_args.kwargs == {
        "agent_version": client.connect.await_args.kwargs["agent_version"],
        "protocol_version": 10,
        "runs_on": expected_runs_on,
        "openclaw_status": expected_status,
    }


@pytest.mark.parametrize(
    ("error", "code"),
    [
        pytest.param(CloudConnectionAlreadyActiveError("taken"), "agent_connection_already_active", id="another"),
        pytest.param(CloudAgentMoveInProgressError("handing over"), "agent_move_in_progress", id="moving"),
        pytest.param(CloudAgentRunsInCloudError("runs in cloud"), "agent_runs_in_cloud", id="runs-in-cloud"),
        pytest.param(CloudAgentRunsOnComputerError("on computer"), "agent_runs_on_computer", id="runs-on-computer"),
        pytest.param(CloudConnectionError("network down"), None, id="network-error-has-no-code"),
    ],
)
async def test_a_refused_connect_reports_its_code_in_the_registry(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, error: Exception, code: str | None
) -> None:
    client = MagicMock()
    client.connect = AsyncMock(side_effect=error)
    client.ping = AsyncMock()

    loop = await _run_loop(monkeypatch=monkeypatch, tmp_path=tmp_path, client=client)

    ping = loop.registry.snapshot_tasks()["ping_loop"]
    assert ping["last_error_code"] == code
    assert ping["last_error"] == str(error)
    assert ping["consecutive_errors"] == 1
    client.ping.assert_not_awaited()
    # Waiting, never giving up the sign-in: the token stays for the next attempt.
    loop.creds_storage.clear.assert_not_called()


@pytest.mark.parametrize(
    ("error", "next_knock_in"),
    [
        # The cloud machine lets go within seconds of its DISCONNECT: knock again soon.
        pytest.param(CloudAgentMoveInProgressError("handing over"), (HAND_OVER_RETRY_S, HAND_OVER_RETRY_S), id="hand-over"),
        # Standing by while the agent runs elsewhere: the usual backoff (10 s after a first refusal).
        pytest.param(CloudAgentRunsInCloudError("runs in cloud"), (10.0, 10.5), id="runs-in-cloud"),
        pytest.param(CloudConnectionError("network down"), (10.0, 10.5), id="network-error"),
    ],
)
async def test_a_hand_over_is_knocked_on_again_soon(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, error: Exception, next_knock_in: tuple[float, float]
) -> None:
    client = MagicMock()
    client.connect = AsyncMock(side_effect=error)
    client.ping = AsyncMock()
    sleeps: list[float] = []

    await _run_loop(monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, sleeps=sleeps)

    [slept] = sleeps
    low, high = next_knock_in
    assert low <= slept <= high


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(CloudAgentRunsInCloudError("runs in cloud"), id="runs-in-cloud"),
        pytest.param(CloudAgentMoveInProgressError("handing over"), id="moving"),
    ],
)
async def test_a_refused_connect_goes_on_cron_standby(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, error: Exception
) -> None:
    """A second copy of the owner's agent must not run their scheduled tasks beside the first."""
    client = MagicMock()
    client.connect = AsyncMock(side_effect=error)

    await _run_loop(monkeypatch=monkeypatch, tmp_path=tmp_path, client=client)

    assert CronStandby(tmp_path, plugin_factory=_NoPlugin).is_standby() is True


@pytest.mark.parametrize(
    ("openclaw_status", "stops"),
    [
        pytest.param("running", True, id="running-stops"),
        pytest.param("starting", True, id="coming-up-stops"),
        pytest.param("error", True, id="crash-looping-stops"),
        pytest.param("stopped", False, id="already-stopped"),
    ],
)
async def test_a_revoked_token_stops_openclaw(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, openclaw_status: str, stops: bool
) -> None:
    """The agent moved elsewhere: Telegram and WhatsApp must not answer from two machines."""
    client = MagicMock()
    client.ping = AsyncMock(side_effect=CloudAuthError("Invalid agent token.", status_code=401))
    client.disconnect = AsyncMock(side_effect=CloudAuthError("Invalid agent token.", status_code=401))

    loop = await _run_loop(
        monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, session=_Sess(), openclaw_status=openclaw_status
    )

    loop.creds_storage.clear.assert_called_once()
    loop.session_storage.clear.assert_called_once()
    assert loop.container_mgr.stop.call_count == (1 if stops else 0)


async def test_a_refused_old_token_does_not_undo_a_new_sign_in(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """The owner signs in while a request with the token before it is on its way."""
    client = MagicMock()

    async def refused_after_a_new_sign_in(**_kwargs: Any) -> None:
        credentials.return_value = MagicMock(agent_token="sca_new")
        raise CloudAuthError("Invalid agent token.", status_code=401)

    client.ping = AsyncMock(side_effect=refused_after_a_new_sign_in)
    client.connect = AsyncMock(side_effect=CloudConnectionError("network down"))
    credentials = MagicMock(return_value=MagicMock(agent_token="sca_test_token"))

    loop = await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        sessions=[_Sess(), None],
        credentials=credentials,
        openclaw_status="running",
    )

    client.ping.assert_awaited_once()
    client.connect.assert_awaited_once()
    loop.creds_storage.clear.assert_not_called()
    loop.container_mgr.stop.assert_not_called()


async def test_a_non_401_auth_error_leaves_openclaw_running(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    client = MagicMock()
    client.ping = AsyncMock(side_effect=CloudAuthError("Forbidden", status_code=403))

    loop = await _run_loop(
        monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, session=_Sess(), openclaw_status="running"
    )

    loop.container_mgr.stop.assert_not_called()
    loop.creds_storage.clear.assert_not_called()


async def test_a_revoked_token_on_a_command_ack_stops_openclaw(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    client = MagicMock()
    client.ping = AsyncMock(side_effect=CloudAuthError("Invalid agent token.", status_code=401))
    result_store = CommandResultStore()
    work = RemoteCommandWork(
        command_id=UUID("dddddddd-dddd-4ddd-8ddd-dddddddddddd"),
        command_type="start",
        issued_at=MagicMock(),
        received_at_iso="2026-11-14T00:00:00+00:00",
        instance_id=_INSTANCE,
        protocol_version=AGENT_PROTOCOL_VERSION,
    )
    await result_store.set_pending_ack(
        CompletedRemoteCommand(work=work, outcome="completed", error=None, executed_at_iso="2026-11-14T00:00:01+00:00")
    )

    loop = await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        session=_Sess(),
        openclaw_status="running",
        result_store=result_store,
    )

    loop.creds_storage.clear.assert_called_once()
    loop.container_mgr.stop.assert_called_once()
    assert await result_store.get_pending_ack() is None


async def test_the_first_connect_starts_the_restore(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    """A fresh install signs in after the container started: sign-ins come back on connect."""
    restore = _FakeRestore()
    client = _connecting_client()

    await _run_loop(
        monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, restore=restore, openclaw_status="stopped"
    )

    assert restore.started == [{"token": "sca_test_token", "openclaw_status": "stopped"}]


@pytest.mark.parametrize(
    ("session", "connect_error"),
    [
        pytest.param(_Sess(), None, id="session-already-there"),
        pytest.param(None, CloudAgentRunsInCloudError("runs in cloud"), id="connect-refused"),
    ],
)
async def test_no_restore_without_a_fresh_connect(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, session: Any, connect_error: Exception | None
) -> None:
    restore = _FakeRestore()
    client = _connecting_client()
    if connect_error is not None:
        client.connect = AsyncMock(side_effect=connect_error)

    await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        session=session,
        openclaw_status="stopped" if session is None else "running",
        restore=restore,
    )

    assert restore.started == []


async def test_a_moved_away_agent_waits_for_a_new_sign_in_and_connects_with_it(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """The goodbye retires the token, so the loop is quiet until the owner signs in here again."""
    client = _connecting_client()
    client.disconnect = AsyncMock()
    # The answer to the cloud's command goes out with a ping; the next one follows the new connect.
    result_store = CommandResultStore()
    work = RemoteCommandWork(
        command_id=UUID("dddddddd-dddd-4ddd-8ddd-dddddddddddd"),
        command_type="disconnect",
        issued_at=datetime(2026, 12, 24, tzinfo=UTC),
        received_at_iso="2026-12-24T00:00:00+00:00",
        instance_id=_INSTANCE,
        protocol_version=AGENT_PROTOCOL_VERSION,
    )
    await result_store.set_pending_ack(
        CompletedRemoteCommand(work=work, outcome="completed", error=None, executed_at_iso="2026-12-24T00:00:01+00:00")
    )
    waits: list[int] = []

    def sign_in_after_a_while(loop: _Loop) -> bool:
        waits.append(client.connect.await_count)
        loop.session_storage.load.return_value = None
        if len(waits) == 3:
            loop.creds_storage.load.return_value = MagicMock(agent_token="sca_new")
        return len(waits) <= 3

    await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        session=_Sess(),
        result_store=result_store,
        on_sleep=sign_in_after_a_while,
    )

    client.disconnect.assert_awaited_once()
    assert waits == [0, 0, 0, 1]


async def test_a_killed_agent_closes_its_old_session_and_connects_anew(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    """The cloud starts OpenClaw on a connect only, and it still takes pings for the old session."""
    old = MagicMock(agent_instance_id=UUID("dddddddd-dddd-4ddd-8ddd-dddddddddddd"), protocol_version=10)
    new = MagicMock(agent_instance_id=_INSTANCE, protocol_version=10)
    client = _connecting_client()
    client.disconnect = AsyncMock(side_effect=[CloudConnectionError("no network yet"), None])
    rounds: list[float] = []

    loop = await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        # The network comes up a round later; the third round goes on with the new session.
        sessions=[old, old, new, new],
        sleeps=rounds,
        on_sleep=lambda _loop: len(rounds) < 3,
    )

    assert client.disconnect.await_count == 2
    client.disconnect.assert_awaited_with(agent_instance_id=old.agent_instance_id, revoke_tokens=False)
    loop.session_storage.clear.assert_called_once()
    client.connect.assert_awaited_once()
    assert client.connect.await_args.kwargs["openclaw_status"] == "stopped"
    assert [call.kwargs["agent_instance_id"] for call in client.ping.await_args_list] == [_INSTANCE, _INSTANCE]


@pytest.mark.parametrize("openclaw_status", ["running", "starting"])
async def test_a_restarted_control_process_keeps_the_session_of_a_working_openclaw(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, openclaw_status: str
) -> None:
    session = MagicMock(agent_instance_id=_INSTANCE, protocol_version=10)
    client = _connecting_client()
    client.disconnect = AsyncMock()

    await _run_loop(
        monkeypatch=monkeypatch, tmp_path=tmp_path, client=client, session=session, openclaw_status=openclaw_status
    )

    client.disconnect.assert_not_awaited()
    client.connect.assert_not_awaited()
    assert client.ping.await_args.kwargs["agent_instance_id"] == _INSTANCE


async def test_an_openclaw_that_was_stopped_later_does_not_end_the_session(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    session = MagicMock(agent_instance_id=_INSTANCE, protocol_version=10)
    client = _connecting_client()
    client.disconnect = AsyncMock()

    def stopped_by_the_owner(loop: _Loop) -> bool:
        loop.container_mgr.probe_openclaw_status.return_value = ("stopped", None)
        return client.ping.await_count < 2

    await _run_loop(
        monkeypatch=monkeypatch,
        tmp_path=tmp_path,
        client=client,
        session=session,
        openclaw_status="running",
        on_sleep=stopped_by_the_owner,
    )

    assert client.ping.await_count == 2
    client.disconnect.assert_not_awaited()
    client.connect.assert_not_awaited()


@pytest.mark.parametrize(
    ("error", "expected"),
    [
        pytest.param(CloudConnectionError("network down"), ["started", "offline"], id="no-connection"),
        pytest.param(CloudAgentRunsInCloudError("runs in cloud"), ["started"], id="refused-is-not-offline"),
        pytest.param(None, ["started"], id="connected"),
    ],
)
async def test_the_owners_list_of_events_hears_about_the_connection(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, error: Exception | None, expected: list[str]
) -> None:
    now = [1_798_190_000.0]
    feed = EventFeed(clock=lambda: now[0])
    install_event_feed(feed)
    client = _connecting_client()
    if error is not None:
        client.connect = AsyncMock(side_effect=error)
    rounds = [0]

    def _minutes_pass(_loop: _Loop) -> bool:
        now[0] += 60
        rounds[0] += 1
        return rounds[0] < 3

    try:
        await _run_loop(
            monkeypatch=monkeypatch,
            tmp_path=tmp_path,
            client=client,
            openclaw_status="running",
            on_sleep=_minutes_pass,
        )
    finally:
        install_event_feed(None)
    assert [event["kind"] for event in reversed((feed.snapshot() or {})["events"])] == expected
