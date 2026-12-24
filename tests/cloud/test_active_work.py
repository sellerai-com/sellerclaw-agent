"""Whether OpenClaw works right now, and holding it still for an update.

The answers are the ones OpenClaw 2026.12.17 gave in the image, shortened.
"""

from __future__ import annotations

from collections.abc import Iterator
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest.mock import MagicMock

import pytest
from openclaw_diagnostics.gateway import GatewayError, GatewayUnreachableError

from sellerclaw_agent.cloud import active_work
from sellerclaw_agent.cloud.active_work import Busy, Held, WorkReason, hold, is_held, read_active_work, release
from sellerclaw_agent.cloud.edge_sse_common import make_openclaw_gate

pytestmark = pytest.mark.unit

_SAFE = {"safe": True, "counts": {"totalActive": 0}, "blockers": [], "summary": "safe to restart now"}
_CRON_IDLE = {"enabled": True, "jobs": 0, "nextWakeAtMs": None}
_SUSPENSION = "96923f61-f488-4294-af05-d81aa426d9fd"


def _unsafe(*blockers: tuple[str, int]) -> dict[str, Any]:
    return {
        "safe": False,
        "blockers": [
            {"kind": kind, "count": count, "message": f"{count} active: agent:supervisor:direct:chat-1"}
            for kind, count in blockers
        ],
    }


def _ready(expires_at: datetime) -> dict[str, Any]:
    return {
        "status": "ready",
        "suspensionId": _SUSPENSION,
        "expiresAtMs": int(expires_at.timestamp() * 1000),
        "activeCount": 0,
        "blockers": [],
        "writeCustody": [],
    }


@pytest.fixture(autouse=True)
def _quick_and_not_held(monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    monkeypatch.setattr(active_work, "_OPEN_CALL_RETRY_S", 0.0)
    monkeypatch.setattr(active_work, "_held_until", 0.0)
    yield


async def test_nothing_running_reports_the_next_scheduled_run(fake_whatsapp_gateway: Any) -> None:
    fake_whatsapp_gateway.script("gateway.restart.preflight", _SAFE)
    fake_whatsapp_gateway.script("cron.status", {"enabled": True, "jobs": 1, "nextWakeAtMs": 1_798_160_400_000})

    work = await read_active_work(fake_whatsapp_gateway.factory)

    assert work.reasons == ()
    assert work.next_scheduled_run_at == datetime.fromtimestamp(1_798_160_400, tz=UTC)


async def test_running_work_is_named_by_kind_and_count_only(fake_whatsapp_gateway: Any) -> None:
    fake_whatsapp_gateway.script("gateway.restart.preflight", _unsafe(("cron-run", 1), ("reply", 2)))
    fake_whatsapp_gateway.script("cron.status", _CRON_IDLE)

    work = await read_active_work(fake_whatsapp_gateway.factory)

    assert work.reasons == (WorkReason("cron-run", 1), WorkReason("reply", 2))
    assert work.next_scheduled_run_at is None


async def test_a_call_that_ends_in_a_moment_is_not_work(fake_whatsapp_gateway: Any) -> None:
    """Our own ping asks the gateway things too, and each call counts as an open request."""
    fake_whatsapp_gateway.script(
        "gateway.restart.preflight", _unsafe(("root-request", 1)), _unsafe(("root-request", 2)), _SAFE
    )
    fake_whatsapp_gateway.script("cron.status", _CRON_IDLE)

    assert (await read_active_work(fake_whatsapp_gateway.factory)).reasons == ()


async def test_a_call_that_does_not_end_is_work(fake_whatsapp_gateway: Any) -> None:
    """An owner signing in to ChatGPT keeps one open for minutes."""
    fake_whatsapp_gateway.script("gateway.restart.preflight", _unsafe(("root-request", 1)))
    fake_whatsapp_gateway.script("cron.status", _CRON_IDLE)

    assert (await read_active_work(fake_whatsapp_gateway.factory)).reasons == (WorkReason("root-request", 1),)


@pytest.mark.parametrize("answer", [None, {}, {"safe": False}, {"safe": "yes", "blockers": "?"}])
async def test_an_answer_that_does_not_say_safe_is_not_safe(fake_whatsapp_gateway: Any, answer: Any) -> None:
    fake_whatsapp_gateway.script("gateway.restart.preflight", answer)
    fake_whatsapp_gateway.script("cron.status", _CRON_IDLE)

    assert (await read_active_work(fake_whatsapp_gateway.factory)).reasons == (WorkReason("other", 1),)


async def test_hold_and_release(fake_whatsapp_gateway: Any) -> None:
    expires_at = datetime.now(UTC).replace(microsecond=0) + timedelta(seconds=120)
    fake_whatsapp_gateway.script("gateway.suspend.prepare", _ready(expires_at))
    fake_whatsapp_gateway.script("gateway.suspend.resume", {"ok": True, "status": "running", "resumed": True})

    held = await hold(fake_whatsapp_gateway.factory)
    assert held == Held(suspension_id=_SUSPENSION, expires_at=expires_at)
    assert is_held()

    await release(_SUSPENSION, fake_whatsapp_gateway.factory)
    assert not is_held()
    assert [(method, params) for method, params, _timeout in fake_whatsapp_gateway.calls] == [
        (
            "gateway.suspend.prepare",
            {"requestId": "sellerclaw-desktop-update", "terminalPolicy": "terminate", "drain": False},
        ),
        ("gateway.suspend.resume", {"suspensionId": _SUSPENSION}),
    ]


async def test_hold_is_refused_while_the_agent_works(fake_whatsapp_gateway: Any) -> None:
    fake_whatsapp_gateway.script(
        "gateway.suspend.prepare", {"status": "busy", "retryAfterMs": 20000, **_unsafe(("agent-run", 1))}
    )

    assert await hold(fake_whatsapp_gateway.factory) == Busy((WorkReason("agent-run", 1),))
    assert not is_held()


async def test_a_message_waits_while_openclaw_is_held(fake_whatsapp_gateway: Any) -> None:
    """The gate caches "running" for a few seconds; a message let through then would be refused."""
    supervisor = MagicMock()
    supervisor.probe_openclaw_status.return_value = ("running", None)
    gate = make_openclaw_gate(supervisor)
    assert await gate() == (True, "running", None)

    fake_whatsapp_gateway.script("gateway.suspend.prepare", _ready(datetime.now(UTC) + timedelta(seconds=120)))
    await hold(fake_whatsapp_gateway.factory)

    assert await gate() == (False, "held", None)


async def test_a_hold_ends_by_itself(fake_whatsapp_gateway: Any) -> None:
    fake_whatsapp_gateway.script("gateway.suspend.prepare", _ready(datetime.now(UTC) - timedelta(seconds=1)))
    await hold(fake_whatsapp_gateway.factory)
    assert not is_held()


async def test_gateway_failures_reach_the_caller(fake_whatsapp_gateway: Any) -> None:
    fake_whatsapp_gateway.script("gateway.suspend.prepare", GatewayError("UNAVAILABLE"))
    with pytest.raises(GatewayError, match="UNAVAILABLE"):
        await hold(fake_whatsapp_gateway.factory)
    fake_whatsapp_gateway.unreachable = True
    with pytest.raises(GatewayUnreachableError):
        await read_active_work(fake_whatsapp_gateway.factory)
