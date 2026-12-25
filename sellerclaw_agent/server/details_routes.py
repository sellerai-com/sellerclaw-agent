"""``/details``: what the agent is doing and how it stands, for the SellerClaw program's own screen.

And the plugin's side of it: short notes about what only the plugin sees. Both read or fill
:mod:`sellerclaw_agent.server.event_feed`. Two things are asked for, and only while that screen is
open: OpenClaw when the next scheduled task is due, and the cloud how many credits are left.
"""

from __future__ import annotations

import asyncio
import math
import time
from collections.abc import Awaitable, Callable
from contextlib import AbstractAsyncContextManager
from dataclasses import dataclass, field
from datetime import UTC, datetime
from typing import Annotated, Any, Final, Literal

import structlog
from fastapi import APIRouter, Depends
from openclaw_diagnostics.gateway import GatewayConnection, GatewayError
from pydantic import BaseModel, Field

from sellerclaw_agent import __version__
from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.cron_runs_backfill import CRON_READ_SCOPES, CronGateway, is_mirrored_job
from sellerclaw_agent.cloud.settings import get_openclaw_version
from sellerclaw_agent.server.deps import _data_dir, require_local_api_key
from sellerclaw_agent.server.event_feed import MAX_TEXT, EventFeed, get_event_feed
from sellerclaw_agent.server.media_upload import require_hooks_token
from sellerclaw_agent.subscription.monitor import get_ai_subscription_monitor

_log = structlog.get_logger(__name__)

#: The screen asks every few seconds, the schedule changes a few times a day.
NEXT_TASK_TTL_S: Final = 30.0
#: Credits go down with every answer, but nobody watches them by the second.
CREDITS_TTL_S: Final = 60.0
_CALL_TIMEOUT_S: Final = 3.0

router = APIRouter(prefix="/details", dependencies=[Depends(require_local_api_key)])
plugin_router = APIRouter(prefix="/internal/openclaw/notes", dependencies=[Depends(require_hooks_token)])


class NextTask(BaseModel):
    name: str
    at: datetime


class Credits(BaseModel):
    left: float
    #: When the plan brings new ones; ``None``: it does not, or we were not told.
    renews_at: datetime | None = None
    observed_at: datetime


class DetailsResponse(BaseModel):
    version: str
    #: The program puts it into a report; the owner does not see it.
    openclaw_version: str | None = None
    #: Since when OpenClaw runs, as far as this process saw.
    up_since: datetime | None = None
    #: ``kind``: idle, chat, whatsapp, telegram, task, work, waiting, limit. ``None``: not known.
    now: dict[str, Any] | None = None
    #: The newest first.
    events: list[dict[str, Any]] = Field(default_factory=list)
    messengers: list[dict[str, Any]] = Field(default_factory=list)
    #: The owner's own plan as the ping reports it; ``None``: credits.
    plan: dict[str, Any] | None = None
    #: Only for an agent that works on them.
    credits: Credits | None = None
    next_task: NextTask | None = None


def _open_gateway() -> AbstractAsyncContextManager[CronGateway]:
    return GatewayConnection(scopes=CRON_READ_SCOPES)


@dataclass
class Schedule:
    """The owner's next task, asked for at most once in :data:`NEXT_TASK_TTL_S`."""

    gateway: Callable[[], AbstractAsyncContextManager[CronGateway]] = _open_gateway
    clock: Callable[[], float] = time.monotonic
    _asked_at: float | None = field(default=None, init=False)
    _next: NextTask | None = field(default=None, init=False)

    async def next_task(self) -> NextTask | None:
        now = self.clock()
        if self._asked_at is None or now - self._asked_at >= NEXT_TASK_TTL_S:
            self._asked_at = now
            try:
                async with self.gateway() as gateway:
                    page = await gateway.call(
                        "cron.list",
                        {"includeDisabled": False, "limit": 200, "includeDeliveryPreviews": False},
                        timeout=_CALL_TIMEOUT_S,
                    )
                self._next = _soonest(page)
            except (GatewayError, OSError, TimeoutError) as exc:
                _log.debug("next_task_unknown", error=str(exc)[:200])
                self._next = None
        return self._next


def _soonest(page: Any) -> NextTask | None:
    """Of the owner's own tasks: OpenClaw's housekeeping jobs mean nothing to them."""
    jobs = page.get("jobs") if isinstance(page, dict) else None
    due: list[tuple[int, str]] = []
    for job in jobs if isinstance(jobs, list) else []:
        if not is_mirrored_job(job) or job.get("enabled") is False:
            continue
        state = job.get("state")
        at = state.get("nextRunAtMs") if isinstance(state, dict) else None
        name = job.get("name")
        if isinstance(at, int) and isinstance(name, str) and name.strip():
            due.append((at, " ".join(name.split())[:MAX_TEXT]))
    if not due:
        return None
    at, name = min(due)
    return NextTask(name=name, at=datetime.fromtimestamp(at / 1000, tz=UTC))


async def _ask_billing() -> dict[str, Any] | None:
    return await SellerClawConnectionClient(credentials_storage=CredentialsStorage(_data_dir())).fetch_billing_overview()


@dataclass
class CreditsLeft:
    """What the cloud last said, at most :data:`CREDITS_TTL_S` old. Asked for on the side: the
    screen never waits for the cloud, it reads the answer the next time it asks."""

    ask: Callable[[], Awaitable[dict[str, Any] | None]] = _ask_billing
    clock: Callable[[], float] = time.monotonic
    _asked_at: float | None = field(default=None, init=False)
    _asking: asyncio.Task[None] | None = field(default=None, init=False)
    _last: Credits | None = field(default=None, init=False)

    def last(self) -> Credits | None:
        now = self.clock()
        old = self._asked_at is None or now - self._asked_at >= CREDITS_TTL_S
        # Of the time the screen was closed: not shown as today's.
        if self._asked_at is not None and now - self._asked_at >= 2 * CREDITS_TTL_S:
            self._last = None
        if old and (self._asking is None or self._asking.done()):
            self._asked_at = now
            self._asking = asyncio.create_task(self._refresh())
        return self._last

    async def _refresh(self) -> None:
        try:
            self._last = _credits(await self.ask())
        except Exception as exc:  # noqa: BLE001 - without them the screen only has a line less
            _log.debug("credits_unknown", error=str(exc)[:200])
            self._last = None


def _credits(overview: Any) -> Credits | None:
    balance = overview.get("balance") if isinstance(overview, dict) else None
    period = balance.get("active_period") if isinstance(balance, dict) else None
    if not isinstance(balance, dict) or not isinstance(period, dict):
        return None
    try:
        left = float(str(period.get("balance")))
    except ValueError:
        return None
    if not math.isfinite(left):
        return None
    renews = balance.get("subscription_state") == "active" and not balance.get("subscription_ends_at")
    try:
        renews_at = datetime.fromisoformat(period["period_end"]) if renews else None
    except (KeyError, TypeError, ValueError):
        renews_at = None
    return Credits(left=max(0.0, left), renews_at=renews_at, observed_at=datetime.now(tz=UTC))


_schedule = Schedule()
_credits_left = CreditsLeft()


def _get_schedule() -> Schedule:
    return _schedule


def _get_credits() -> CreditsLeft:
    return _credits_left


@router.get("")
async def details(
    feed: Annotated[EventFeed, Depends(get_event_feed)],
    schedule: Annotated[Schedule, Depends(_get_schedule)],
    credits_left: Annotated[CreditsLeft, Depends(_get_credits)],
) -> DetailsResponse:
    monitor = get_ai_subscription_monitor()
    plan = monitor.latest_payload() if monitor is not None else None
    return DetailsResponse(
        version=__version__,
        openclaw_version=get_openclaw_version(),
        now=feed.now(),
        plan=plan,
        credits=credits_left.last() if plan is None else None,
        next_task=await schedule.next_task(),
        **(feed.snapshot() or {}),
    )


class Note(BaseModel):
    """One moment only the plugin sees. No message text."""

    kind: Literal["task_started", "task_finished", "message_waits", "message_through", "message_refused"]
    job_id: str = Field(default="", max_length=200)
    name: str | None = Field(default=None, max_length=500)
    status: str | None = Field(default=None, max_length=40)
    seconds: float | None = None
    channel: str | None = Field(default=None, max_length=80)


@plugin_router.post("", status_code=204)
async def note(note: Note, feed: Annotated[EventFeed, Depends(get_event_feed)]) -> None:
    match note.kind:
        case "task_started":
            feed.task_started(note.job_id, note.name)
        case "task_finished":
            feed.task_finished(note.job_id, note.name, status=note.status, seconds=note.seconds)
        case "message_waits":
            feed.message_waits(note.channel)
        case "message_through":
            feed.message_through()
        case "message_refused":
            feed.message_refused()
