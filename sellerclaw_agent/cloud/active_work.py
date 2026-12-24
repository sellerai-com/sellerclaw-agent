"""Ask OpenClaw whether it is working right now, and hold it still for an update.

For a program that is about to replace this container (``/activity``). ``sessions.list`` is not
enough for that: it misses cron runs, sub-agents and background commands, which the gateway counts
itself in ``gateway.restart.preflight``. The gateway can also refuse new work for two minutes
(``gateway.suspend.prepare``), so nothing starts between the question and the update.
"""

from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any, Final

from openclaw_diagnostics.gateway import GatewayConnection, GatewayError

from sellerclaw_agent.cloud.whatsapp_channel import GatewayFactory, default_gateway_factory

#: Holds are renewed by naming the same request; another name is refused while one is held.
_HOLD_REQUEST_ID: Final = "sellerclaw-desktop-update"

#: How the gateway counts any call in progress, our own short ones included (the ping asks it every
#: ten seconds). One of ours is gone in a moment; an owner's sign-in in progress is not.
_OPEN_CALL: Final = "root-request"
_OPEN_CALL_TRIES: Final = 6
_OPEN_CALL_RETRY_S: Final = 0.4


@dataclass(frozen=True)
class WorkReason:
    """What the agent is busy with, in the gateway's own words (``cron-run``, ``reply``…)."""

    kind: str
    count: int


@dataclass(frozen=True)
class ActiveWork:
    reasons: tuple[WorkReason, ...]
    next_scheduled_run_at: datetime | None


@dataclass(frozen=True)
class Held:
    """The gateway takes no new work until ``expires_at``, then opens by itself."""

    suspension_id: str
    expires_at: datetime


@dataclass(frozen=True)
class Busy:
    reasons: tuple[WorkReason, ...]


#: Until when the last hold lasts, on this process's clock.
_held_until = 0.0


def is_held() -> bool:
    """OpenClaw refuses new work now, so an owner's message has to wait (see ``make_openclaw_gate``)."""
    return time.monotonic() < _held_until


def _read_gateway_factory() -> GatewayConnection:
    return GatewayConnection(scopes=("operator.read",))


async def read_active_work(gateway_factory: GatewayFactory = _read_gateway_factory) -> ActiveWork:
    async with gateway_factory() as gateway:

        async def preflight() -> tuple[Any, tuple[WorkReason, ...]]:
            answer = await gateway.call("gateway.restart.preflight", {})
            safe = isinstance(answer, dict) and answer.get("safe") is True
            return answer, () if safe else _reasons(answer)

        _answer, reasons = await _past_open_calls(preflight)
        cron = await gateway.call("cron.status", {})
    return ActiveWork(
        reasons=reasons,
        next_scheduled_run_at=_time(cron.get("nextWakeAtMs")) if isinstance(cron, dict) else None,
    )


async def hold(gateway_factory: GatewayFactory = default_gateway_factory) -> Held | Busy:
    """Close the gateway for new work if nothing is running; called again, it renews the hold."""
    global _held_until
    async with gateway_factory() as gateway:

        async def prepare() -> tuple[Any, tuple[WorkReason, ...]]:
            answer = await gateway.call(
                "gateway.suspend.prepare",
                # A terminal the owner left open in the browser does not hold an update back.
                {"requestId": _HOLD_REQUEST_ID, "terminalPolicy": "terminate", "drain": False},
            )
            ready = isinstance(answer, dict) and answer.get("status") == "ready"
            return answer, () if ready else _reasons(answer)

        answer, reasons = await _past_open_calls(prepare)
    if reasons:
        return Busy(reasons)
    expires_at = _time(answer.get("expiresAtMs"))
    suspension_id = answer.get("suspensionId")
    if expires_at is None or not isinstance(suspension_id, str):
        raise GatewayError("gateway.suspend.prepare answered without a suspension")
    _held_until = time.monotonic() + (expires_at - datetime.now(UTC)).total_seconds()
    return Held(suspension_id=suspension_id, expires_at=expires_at)


async def release(suspension_id: str, gateway_factory: GatewayFactory = default_gateway_factory) -> None:
    global _held_until
    async with gateway_factory() as gateway:
        await gateway.call("gateway.suspend.resume", {"suspensionId": suspension_id})
    _held_until = 0.0


async def _past_open_calls(
    ask: Callable[[], Awaitable[tuple[Any, tuple[WorkReason, ...]]]],
) -> tuple[Any, tuple[WorkReason, ...]]:
    """``ask`` until the answer is about real work, not about a call that is ending anyway."""
    for _ in range(_OPEN_CALL_TRIES - 1):
        answer, reasons = await ask()
        if not reasons or any(reason.kind != _OPEN_CALL for reason in reasons):
            return answer, reasons
        await asyncio.sleep(_OPEN_CALL_RETRY_S)
    return await ask()


def _reasons(answer: Any) -> tuple[WorkReason, ...]:
    """Kinds and counts only: a blocker's message names chats and runs. Never empty — a refusal
    without a stated reason is still a refusal."""
    blockers = answer.get("blockers") if isinstance(answer, dict) else None
    counts: dict[str, int] = {}
    for blocker in blockers if isinstance(blockers, list) else []:
        if not isinstance(blocker, dict) or not isinstance(blocker.get("kind"), str):
            continue
        count = blocker.get("count")
        kind = blocker["kind"]
        counts[kind] = counts.get(kind, 0) + (count if isinstance(count, int) else 1)
    return tuple(WorkReason(kind, count) for kind, count in counts.items()) or (WorkReason("other", 1),)


def _time(epoch_ms: Any) -> datetime | None:
    if isinstance(epoch_ms, bool) or not isinstance(epoch_ms, (int, float)) or epoch_ms <= 0:
        return None
    return datetime.fromtimestamp(epoch_ms / 1000, tz=UTC)
