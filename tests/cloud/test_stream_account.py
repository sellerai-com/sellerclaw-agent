"""A cloud stream belongs to the account it was opened for, not to the machine."""

from __future__ import annotations

import asyncio
import json
from collections.abc import AsyncIterator, Callable
from pathlib import Path
from typing import Any
from uuid import uuid4

import httpx
import pytest
from sellerclaw_agent.cloud import chat_listener, hooks_listener, unified_listener
from sellerclaw_agent.cloud.connection_state import EdgeSessionStorage
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.server.storage import ManifestStorage
from sellerclaw_agent.test_manifest_fixtures import load_manifest_v2_mapping

pytestmark = pytest.mark.unit


class _RunningOpenClaw:
    def probe_openclaw_status(self) -> tuple[str, str | None]:
        return "running", None


class _TwoAccounts:
    """A cloud that keeps the first account's stream open while somebody else signs in, and the
    gateway of the one OpenClaw both could reach."""

    def __init__(self, *, sign_in_as: Callable[[str], None], stop: asyncio.Event, late_event: tuple[str, Any]) -> None:
        self.tokens: list[str] = []
        self.reached_openclaw: list[dict[str, Any]] = []
        self._sign_in_as = sign_in_as
        self._stop = stop
        self._late_event = late_event

    async def _first_account_events(self) -> AsyncIterator[bytes]:
        yield b"event: heartbeat\ndata: {}\n\n"
        self._sign_in_as("sca_second")
        name, payload = self._late_event
        yield f"event: {name}\ndata: {json.dumps(payload)}\n\n".encode()
        await asyncio.sleep(3600)

    async def __call__(self, request: httpx.Request) -> httpx.Response:
        if request.url.host != "cloud.test":
            self.reached_openclaw.append(json.loads(request.content))
            return httpx.Response(202)
        self.tokens.append(request.headers["Authorization"].removeprefix("Bearer "))
        if len(self.tokens) == 1:
            return httpx.Response(200, content=self._first_account_events())
        self._stop.set()
        return httpx.Response(200, content=b"event: heartbeat\ndata: {}\n\n")


_MESSAGE = ("user_message", {"chat_id": "c1", "agent_id": "supervisor", "user_id": "u1", "text": "hi", "message_id": "m1"})
_HOOK = ("hook_event", {"kind": "tool_activity"})


@pytest.mark.parametrize(
    ("module", "run_loop", "late_event"),
    [
        pytest.param(unified_listener, unified_listener.run_edge_unified_sse_loop, _MESSAGE, id="unified-message"),
        pytest.param(unified_listener, unified_listener.run_edge_unified_sse_loop, _HOOK, id="unified-hook"),
        pytest.param(unified_listener, unified_listener.run_edge_unified_sse_loop, ("heartbeat", {}), id="unified-quiet"),
        pytest.param(chat_listener, chat_listener.run_edge_chat_sse_loop, _MESSAGE, id="chat-message"),
        pytest.param(chat_listener, chat_listener.run_edge_chat_sse_loop, ("heartbeat", {}), id="chat-quiet"),
        pytest.param(hooks_listener, hooks_listener.run_edge_hooks_sse_loop, _HOOK, id="hooks-hook"),
        pytest.param(hooks_listener, hooks_listener.run_edge_hooks_sse_loop, ("heartbeat", {}), id="hooks-quiet"),
    ],
)
async def test_a_stream_ends_when_somebody_else_signs_in(
    module: Any,
    run_loop: Callable[[asyncio.Event], Any],
    late_event: tuple[str, Any],
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SELLERCLAW_API_URL", "http://cloud.test")
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.setattr(
        "sellerclaw_agent.cloud.supervisor_manager.create_supervisor_manager", _RunningOpenClaw
    )
    monkeypatch.setattr(module, "create_supervisor_manager", _RunningOpenClaw, raising=False)
    monkeypatch.setattr(module, "sse_clean_reconnect_sleep", lambda: 0.0)
    monkeypatch.setattr(unified_listener, "_OPENCLAW_STABLE_SECONDS", 0.0)
    ManifestStorage(tmp_path).save(load_manifest_v2_mapping())
    EdgeSessionStorage(tmp_path).save(agent_instance_id=uuid4(), protocol_version=8)

    def sign_in_as(token: str) -> None:
        CredentialsStorage(tmp_path).save(
            user_id=uuid4(), user_email="u@example.com", user_name="U", agent_token=token, connected_at="now"
        )

    sign_in_as("sca_first")
    stop = asyncio.Event()
    cloud = _TwoAccounts(sign_in_as=sign_in_as, stop=stop, late_event=late_event)
    real_client = httpx.AsyncClient
    monkeypatch.setattr(
        httpx, "AsyncClient", lambda **kwargs: real_client(**{**kwargs, "transport": httpx.MockTransport(cloud)})
    )

    await asyncio.wait_for(run_loop(stop), timeout=10.0)

    assert cloud.tokens == ["sca_first", "sca_second"]
    assert cloud.reached_openclaw == []


async def test_no_stream_is_opened_for_an_account_that_left_while_openclaw_was_starting(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SELLERCLAW_API_URL", "http://cloud.test")
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.setattr(unified_listener, "create_supervisor_manager", _RunningOpenClaw)
    ManifestStorage(tmp_path).save(load_manifest_v2_mapping())
    credentials = CredentialsStorage(tmp_path)
    EdgeSessionStorage(tmp_path).save(agent_instance_id=uuid4(), protocol_version=8)
    stop = asyncio.Event()

    def sign_in_as(token: str) -> None:
        credentials.save(
            user_id=uuid4(), user_email="u@example.com", user_name="U", agent_token=token, connected_at="now"
        )

    opened: list[str] = []

    async def openclaw_ready(_gate: Any, _stop: asyncio.Event) -> bool:
        if credentials.load().agent_token == "sca_first":  # type: ignore[union-attr]
            sign_in_as("sca_second")
        return True

    async def consume(*, agent_token: str, **_kwargs: Any) -> None:
        opened.append(agent_token)
        stop.set()

    sign_in_as("sca_first")
    monkeypatch.setattr(unified_listener, "_wait_until_openclaw_ready", openclaw_ready)
    monkeypatch.setattr(unified_listener, "_consume_unified_sse", consume)

    await asyncio.wait_for(unified_listener.run_edge_unified_sse_loop(stop), timeout=10.0)

    assert opened == ["sca_second"]
