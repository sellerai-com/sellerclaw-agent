"""What the agent has been doing, in a few lines the owner reads in the SellerClaw program.

The feed asks nobody anything. It is told what this process learns anyway: the session rows the ping
reads every ten seconds, how that ping went, what the WhatsApp and the plan monitor saw, and a rare
note from the ``sellerclaw-ui`` plugin.

It must never cost the agent anything, so:

* nothing it is told can fail the caller: every observer swallows its own errors;
* the list is short, and so is everything it remembers besides;
* the disk is written at most once a minute, in a thread, and only when something is new;
* a file that cannot be read or written is a shorter list and one line in the log.

No message text and no session key gets in: a WhatsApp key carries a phone number.

All observers and readers run on the event loop, so nothing here is locked.
"""

from __future__ import annotations

import asyncio
import contextlib
import functools
import json
import time
from collections import deque
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, Concatenate, Final, ParamSpec, TypeVar

import structlog

from sellerclaw_agent import __version__
from sellerclaw_agent.async_backoff import sleep_until
from sellerclaw_agent.subscription.state import atomic_write_json

_log = structlog.get_logger(__name__)

P = ParamSpec("P")
R = TypeVar("R")

MAX_EVENTS: Final = 200
KEEP_SECONDS: Final = 14 * 24 * 3600
MAX_FILE_BYTES: Final = 256 * 1024
MAX_TEXT: Final = 120
SAVE_EVERY_S: Final = 60.0
CLOSE_TIMEOUT_S: Final = 2.0

#: A shorter loss of the connection is not worth a line (the program waits as long).
OFFLINE_AFTER_S: Final = 20.0
#: Turns this close to each other are one piece of work: a specialist reports, the agent goes on.
SAME_WORK_S: Final = 60.0
#: One failure is seen from two sides, by the plugin and in the session row.
SAME_FAILURE_S: Final = 60.0
#: The plugin gives a message up after a minute and a half; its "it is through" may get lost.
WAITING_AT_MOST_S: Final = 120.0
#: A task whose end nobody told us about.
TASK_AT_MOST_S: Final = 6 * 3600.0
MAX_TASKS: Final = 20

MESSENGERS: Final = ("whatsapp", "telegram")
_FAILED_RUNS: Final = frozenset({"failed", "timeout"})
#: All an event may carry besides ``at`` and ``kind``.
_DETAILS: Final = ("channel", "name", "provider", "reason", "seconds", "until", "version")

#: Why a messenger does not answer, where only the owner can help.
BOT_TOKEN_REFUSED: Final = "bot_token"


def _harmless(
    method: Callable[Concatenate[EventFeed, P], R],
) -> Callable[Concatenate[EventFeed, P], R | None]:
    @functools.wraps(method)
    def guarded(self: EventFeed, *args: P.args, **kwargs: P.kwargs) -> R | None:
        try:
            return method(self, *args, **kwargs)
        except Exception as exc:  # noqa: BLE001 - a list for reading must not stop the agent
            self._complain(method.__name__, exc)
            return None

    return guarded


def _iso(seconds: float) -> str:
    return datetime.fromtimestamp(seconds, tz=UTC).isoformat(timespec="seconds")


def _text(value: Any) -> str | None:
    text = " ".join(value.split()) if isinstance(value, str) else ""
    return text[:MAX_TEXT] or None


def _number(value: Any) -> float | None:
    is_number = isinstance(value, (int, float)) and not isinstance(value, bool)
    return float(value) if is_number and value > 0 else None


def _kind_of(session_key: Any) -> str:
    """``chat``, a messenger's name, ``task``, or ``work`` for everything else the agent does."""
    parts = session_key.split(":") if isinstance(session_key, str) else []
    if len(parts) < 3 or parts[0] != "agent" or "subagent" in parts:
        return "work"
    if parts[2] == "cron":
        return "task"
    if parts[2] in MESSENGERS:
        return parts[2]
    return "chat" if "sellerclaw-ui" in parts else "work"


@dataclass
class _Messenger:
    connected: bool
    misses: int = 0
    told_down: bool = False
    #: ``BOT_TOKEN_REFUSED``, or nothing we could name.
    reason: str | None = None
    told_reason: bool = False


@dataclass
class EventFeed:
    """``path=None``: nothing is kept on the disk (tests, and a server without the edge session)."""

    path: Path | None = None
    clock: Callable[[], float] = time.time
    _events: deque[dict[str, Any]] = field(default_factory=lambda: deque(maxlen=MAX_EVENTS), init=False)
    _dirty: bool = field(default=False, init=False)
    _complained: set[str] = field(default_factory=set, init=False)

    _openclaw: str | None = field(default=None, init=False)
    _up_since: float | None = field(default=None, init=False)
    _offline_since: float | None = field(default=None, init=False)
    _told_offline: bool = field(default=False, init=False)
    _messengers: dict[str, _Messenger] = field(default_factory=dict, init=False)
    _plan: tuple[str | None, str | None] | None = field(default=None, init=False)
    #: When a plan that is used up is reset, as the plan says.
    _full_until: str | None = field(default=None, init=False)

    #: ``None``: OpenClaw did not say, which is not "nothing".
    _runs: dict[str, float] | None = field(default=None, init=False)
    #: Session → the end of its last run that is in the list already.
    _ended: dict[str, float] = field(default_factory=dict, init=False)
    _tasks: dict[str, tuple[str | None, float]] = field(default_factory=dict, init=False)
    _waiting: tuple[str | None, float] | None = field(default=None, init=False)

    def __post_init__(self) -> None:
        self._born = self.clock()
        self._load()

    # ---- what others tell ----

    @_harmless
    def saw_sessions(self, rows: list[dict[str, Any]] | None) -> None:
        """The rows of ``sessions.list``, or ``None`` when OpenClaw did not answer."""
        if rows is None:
            self._runs = None
            return
        runs: dict[str, float] = {}
        ended: dict[str, float] = {}
        finished: list[tuple[float, str, float | None, bool]] = []
        for row in rows:
            key = row.get("key")
            if not isinstance(key, str):
                continue
            kind = _kind_of(key)
            if row.get("hasActiveRun") is True:
                began = (_number(row.get("startedAt")) or 0) / 1000 or self.clock()
                runs[kind] = min(runs.get(kind, began), began)
            end = (_number(row.get("endedAt")) or 0) / 1000
            if not end:
                continue
            ended[key] = end
            # What ended before this process began is in the list already, or was never seen.
            if end > self._ended.get(key, self._born) and kind not in ("task", "work"):
                took = _number(row.get("runtimeMs"))
                finished.append((end, kind, took and took / 1000, row.get("status") in _FAILED_RUNS))
        self._runs, self._ended = runs, ended
        for end, kind, took, failed in sorted(finished, key=lambda run: run[0]):
            self._ran(kind, end, took, failed=failed)

    @_harmless
    def saw_openclaw(self, status: str | None) -> None:
        if status == "running":
            if self._openclaw != "running":
                self._up_since = self.clock()
                self._add("started")
            self._openclaw = status
        elif status in ("stopped", "error"):
            if self._openclaw == "running":
                self._add("stopped" if status == "stopped" else "failed")
            self._openclaw, self._up_since, self._runs, self._waiting = status, None, None, None
            self._tasks.clear()
            self._messengers.clear()

    @_harmless
    def reached_cloud(self) -> None:
        if self._told_offline:
            self._add("online")
        self._offline_since, self._told_offline = None, False

    @_harmless
    def lost_cloud(self) -> None:
        now = self.clock()
        if self._offline_since is None:
            self._offline_since = now
        elif not self._told_offline and now - self._offline_since >= OFFLINE_AFTER_S:
            self._told_offline = True
            self._add("offline", at=self._offline_since)

    @_harmless
    def saw_channels(self, payload: Any) -> None:
        """OpenClaw's ``channels.status``: which messengers are there and whether they answer."""
        channels = payload.get("channels") if isinstance(payload, dict) else None
        if not isinstance(channels, dict):
            return
        accounts = payload.get("channelAccounts")
        for name in MESSENGERS:
            account = (accounts.get(name) if isinstance(accounts, dict) else None) or [{}]
            state = {**(channels.get(name) or {}), **{k: v for k, v in account[0].items() if v is not None}}
            before = self._messengers.get(name)
            if state.get("healthState") == "logged-out":
                if self._messengers.pop(name, None) is not None:
                    self._add("messenger_unlinked", channel=name)
                continue
            if not state.get("configured") or state.get("enabled") is False or state.get("linked") is False:
                self._messengers.pop(name, None)
                continue
            up = state.get("connected")
            up = up if isinstance(up, bool) else state.get("running") is True
            # OpenClaw gives Telegram up for good only when Telegram does not accept the bot's token.
            refused = name == "telegram" and not up and state.get("terminalDisconnect") is True
            reason = BOT_TOKEN_REFUSED if refused else None
            if before is None:
                self._messengers[name] = _Messenger(connected=up, reason=reason)
                continue
            before.connected, before.reason = up, reason
            before.misses = 0 if up else before.misses + 1
            # WhatsApp renews its connection now and then: one look at a bad moment is no news.
            if before.misses == 2 or (before.told_down and reason and not before.told_reason):
                before.told_down, before.told_reason = True, reason is not None
                self._add("messenger_down", channel=name, reason=reason)
            elif up and before.told_down:
                before.told_down = before.told_reason = False
                self._add("messenger_up", channel=name)

    @_harmless
    def saw_plan(self, status: dict[str, Any] | None) -> None:
        """The plan monitor's payload; ``None``: the agent thinks on credits."""
        provider = _text(status.get("provider")) if status else None
        state = _text(status.get("state")) if status else None
        before, self._plan = self._plan, (provider, state)
        self._full_until = _text(status.get("resumes_at")) if status else None
        if before is None:
            return
        if before[0] != provider:
            self._add("plan", provider=provider)
        elif before[1] == state:
            return
        if state == "limit_reached" and status:
            self._add("limit", provider=provider, until=status.get("resumes_at"))
        elif state == "signed_out":
            self._add("plan_signed_out", provider=provider)
        elif before == (provider, "limit_reached"):
            self._add("limit_over", provider=provider)

    @_harmless
    def task_started(self, job_id: str, name: str | None) -> None:
        if len(self._tasks) >= MAX_TASKS:
            del self._tasks[next(iter(self._tasks))]
        self._tasks[job_id] = (_text(name), self.clock())

    @_harmless
    def task_finished(self, job_id: str, name: str | None, *, status: str | None, seconds: float | None) -> None:
        self._tasks.pop(job_id, None)
        # Held because the plan is used up: the plan has its own line.
        if status != "skipped":
            self._add("task" if status in (None, "ok") else "task_failed", name=name, seconds=seconds)

    @_harmless
    def message_waits(self, channel: str | None) -> None:
        self._waiting = (_text(channel), self.clock())
        self._add("waiting", channel=channel)

    @_harmless
    def message_through(self) -> None:
        self._waiting = None

    @_harmless
    def message_refused(self) -> None:
        self._waiting = None
        self._ran("chat", self.clock(), None, failed=True)

    # ---- what the program reads ----

    @_harmless
    def now(self) -> dict[str, Any] | None:
        """What the agent is busy with; ``kind: idle`` when free, ``None`` while nobody knows."""
        now = self.clock()
        if self._waiting is not None and now - self._waiting[1] < WAITING_AT_MOST_S:
            return {"kind": "waiting", "channel": self._waiting[0], "since": _iso(self._waiting[1])}
        if self._openclaw != "running" or self._runs is None:
            return None
        # Whatever is under way stands still until the plan is reset.
        if self._plan is not None and self._plan[1] == "limit_reached":
            until = self._full_until
            if until is None:
                return {"kind": "limit"}
            if datetime.fromisoformat(until).timestamp() > now:
                return {"kind": "limit", "until": until}
        for kind in ("chat", *MESSENGERS):
            if kind in self._runs:
                return {"kind": kind, "since": _iso(self._runs[kind])}
        self._tasks = {job: task for job, task in self._tasks.items() if now - task[1] < TASK_AT_MOST_S}
        for name, since in self._tasks.values():
            return {"kind": "task", "name": name, "since": _iso(since)}
        for kind in ("task", "work"):
            if kind in self._runs:
                return {"kind": kind, "since": _iso(self._runs[kind])}
        return {"kind": "idle"}

    @_harmless
    def snapshot(self) -> dict[str, Any]:
        self._forget_old()
        return {
            "events": self._in_order()[::-1],
            "messengers": [
                {"channel": name, "connected": its.connected, **({"reason": its.reason} if its.reason else {})}
                for name in MESSENGERS
                if (its := self._messengers.get(name)) is not None
            ],
            "up_since": _iso(self._up_since) if self._up_since is not None else None,
        }

    # ---- the file ----

    async def run(self, stop: asyncio.Event) -> None:
        while not stop.is_set():
            await sleep_until(stop, SAVE_EVERY_S)
            await self.save()

    async def save(self) -> None:
        if self.path is None or not self._dirty:
            return
        self._dirty = False
        try:
            await asyncio.to_thread(atomic_write_json, self.path, self._file())
        except Exception as exc:  # noqa: BLE001 - the list stays in memory, the next minute tries again
            self._dirty = True
            self._complain("save", exc)

    async def close(self) -> None:
        """The agent is going down and does not wait for a slow disk."""
        self.saw_openclaw("stopped")
        with contextlib.suppress(TimeoutError):
            await asyncio.wait_for(self.save(), CLOSE_TIMEOUT_S)

    def _file(self) -> dict[str, Any]:
        self._forget_old()
        return {"version": __version__, "events": [dict(event) for event in self._in_order()]}

    @_harmless
    def _load(self) -> None:
        if self.path is None or not self.path.exists():
            self._dirty = self.path is not None
            return
        if self.path.stat().st_size > MAX_FILE_BYTES:
            raise ValueError("the file is too large")
        saved = json.loads(self.path.read_text(encoding="utf-8"))
        for event in saved["events"]:
            if isinstance(event, dict) and isinstance(event.get("kind"), str):
                self._add(event["kind"], at=datetime.fromisoformat(event["at"]).timestamp(), **{
                    name: event[name] for name in _DETAILS if name in event
                })
        self._dirty = False
        if saved.get("version") != __version__:
            self._add("updated", version=__version__)

    # ---- inside ----

    def _ran(self, kind: str, end: float, took: float | None, *, failed: bool) -> None:
        details = {} if kind == "chat" else {"channel": kind}
        name = ("chat" if kind == "chat" else "messenger") + ("_failed" if failed else "")
        last = self._events[-1] if self._events else None
        if last is not None and last["kind"] == name and last.get("channel") == details.get("channel"):
            gap = (end - (took or 0)) - datetime.fromisoformat(last["at"]).timestamp()
            if failed and gap < SAME_FAILURE_S:
                return
            if not failed and gap < SAME_WORK_S and took and last.get("seconds"):
                last.update(at=_iso(end), seconds=last["seconds"] + max(1, round(took)))
                self._dirty = True
                return
        self._add(name, at=end, seconds=None if failed else took, **details)

    def _add(self, kind: str, *, at: float | None = None, **details: Any) -> None:
        event: dict[str, Any] = {"at": _iso(self.clock() if at is None else at), "kind": kind[:MAX_TEXT]}
        for name, value in details.items():
            known = max(1, round(value)) if name == "seconds" and _number(value) else _text(value)
            if known is not None:
                event[name] = known
        self._events.append(event)
        self._dirty = True

    def _in_order(self) -> list[dict[str, Any]]:
        """A lost connection is told late, with the moment it was lost."""
        return sorted(self._events, key=lambda event: event["at"])

    def _forget_old(self) -> None:
        oldest = _iso(self.clock() - KEEP_SECONDS)
        while self._events and self._events[0]["at"] < oldest:
            self._events.popleft()

    def _complain(self, where: str, exc: Exception) -> None:
        if where not in self._complained:
            self._complained.add(where)
            _log.warning("event_feed_failed", where=where, error=str(exc)[:200] or type(exc).__name__)


_feed = EventFeed()


def install_event_feed(feed: EventFeed | None) -> None:
    global _feed  # noqa: PLW0603
    _feed = feed or EventFeed()


def get_event_feed() -> EventFeed:
    return _feed
