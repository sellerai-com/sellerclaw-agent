from __future__ import annotations

import asyncio
import json
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest
import sellerclaw_agent.server.event_feed as event_feed
from sellerclaw_agent.server.event_feed import MAX_EVENTS, EventFeed

pytestmark = pytest.mark.unit

T0 = 1_798_190_000.0
CHAT = "agent:supervisor:sellerclaw-ui:direct:0b7c"


class Clock:
    def __init__(self) -> None:
        self.now = T0

    def __call__(self) -> float:
        return self.now


@pytest.fixture()
def clock() -> Clock:
    return Clock()


@pytest.fixture()
def feed(clock: Clock) -> EventFeed:
    return EventFeed(clock=clock)


@pytest.fixture()
def make_row() -> Callable[..., dict[str, Any]]:
    """A ``sessions.list`` row; ``began`` / ``ended`` are seconds after T0."""

    def _factory(key: str = CHAT, *, began: float = 1, ended: float | None = None, **extra: Any) -> dict[str, Any]:
        row: dict[str, Any] = {"key": key, "startedAt": int((T0 + began) * 1000), "hasActiveRun": ended is None}
        if ended is not None:
            row |= {"endedAt": int((T0 + ended) * 1000), "runtimeMs": int((ended - began) * 1000), "status": "done"}
        return row | extra

    return _factory


def told(feed: EventFeed) -> list[tuple[Any, ...]]:
    """The feed oldest first, without the times."""
    events = (feed.snapshot() or {})["events"]
    return [tuple(v for k, v in event.items() if k != "at") for event in reversed(events)]


def test_a_run_is_told_once_when_it_ends(feed: EventFeed, clock: Clock, make_row: Callable[..., dict]) -> None:
    feed.saw_openclaw("running")
    feed.saw_sessions([make_row()])
    assert feed.now() == {"kind": "chat", "since": "2026-12-25T09:13:21+00:00"}
    clock.now += 30
    for _ in range(3):
        feed.saw_sessions([make_row(ended=27)])
    assert feed.now() == {"kind": "idle"}
    assert told(feed) == [("started",), ("chat", 26)]


def test_what_ended_before_this_process_is_not_told_again(feed: EventFeed, make_row: Callable[..., dict]) -> None:
    feed.saw_sessions([make_row(began=-60, ended=-20)])
    assert told(feed) == []


@pytest.mark.parametrize(
    ("key", "status", "expected"),
    [
        pytest.param(CHAT, "failed", [("chat_failed",)], id="chat-failed"),
        pytest.param(CHAT, "killed", [("chat", 26)], id="stopped-by-the-owner"),
        pytest.param("agent:supervisor:whatsapp:direct:+4917000", "done", [("messenger", 26, "whatsapp")], id="whatsapp"),
        pytest.param("agent:supervisor:telegram:group:-100", "timeout", [("messenger_failed", "telegram")], id="telegram"),
        pytest.param("agent:ebay:subagent:1f", "done", [], id="a-specialist-works-for-a-chat"),
        pytest.param("agent:supervisor:cron:job:run:1", "done", [], id="a-task-has-its-own-note"),
        pytest.param("global", "done", [], id="unknown"),
    ],
)
def test_runs_by_session(
    feed: EventFeed, make_row: Callable[..., dict], key: str, status: str, expected: list[tuple[Any, ...]]
) -> None:
    feed.saw_sessions([make_row(key, ended=27, status=status)])
    assert told(feed) == expected
    assert "4917000" not in json.dumps(feed.snapshot())


def test_turns_close_together_are_one_line(feed: EventFeed, make_row: Callable[..., dict]) -> None:
    feed.saw_sessions([make_row(began=1, ended=11)])
    feed.saw_sessions([make_row(began=20, ended=25)])
    feed.saw_sessions([make_row(began=200, ended=203)])
    assert told(feed) == [("chat", 15), ("chat", 3)]


def test_one_failure_seen_from_two_sides_is_one_line(feed: EventFeed, clock: Clock, make_row: Callable[..., dict]) -> None:
    clock.now += 5
    feed.message_refused()
    feed.saw_sessions([make_row(ended=6, status="failed")])
    assert told(feed) == [("chat_failed",)]


def test_unknown_is_not_idle(feed: EventFeed, make_row: Callable[..., dict]) -> None:
    assert feed.now() is None
    feed.saw_openclaw("running")
    assert feed.now() is None
    feed.saw_sessions([])
    assert feed.now() == {"kind": "idle"}
    feed.saw_sessions(None)
    assert feed.now() is None


def test_scheduled_task(feed: EventFeed, clock: Clock) -> None:
    feed.saw_openclaw("running")
    feed.saw_sessions([])
    feed.task_started("j1", "Morning  brief")
    assert (feed.now() or {})["name"] == "Morning brief"
    clock.now += 90
    feed.task_finished("j1", "Morning brief", status="ok", seconds=90.2)
    feed.task_finished("j2", "Prices", status="error", seconds=3)
    feed.task_finished("j3", "Held by the plan", status="skipped", seconds=None)
    assert feed.now() == {"kind": "idle"}
    assert told(feed) == [("started",), ("task", "Morning brief", 90), ("task_failed", "Prices", 3)]


def test_a_task_whose_end_got_lost_is_forgotten(feed: EventFeed, clock: Clock) -> None:
    feed.saw_openclaw("running")
    feed.saw_sessions([])
    feed.task_started("j1", "Morning brief")
    clock.now += event_feed.TASK_AT_MOST_S + 1
    assert feed.now() == {"kind": "idle"}


def test_a_waiting_message(feed: EventFeed, clock: Clock) -> None:
    feed.saw_openclaw("running")
    feed.saw_sessions([])
    feed.message_waits("whatsapp")
    assert feed.now() == {"kind": "waiting", "channel": "whatsapp", "since": "2026-12-25T09:13:20+00:00"}
    feed.message_through()
    assert feed.now() == {"kind": "idle"}
    feed.message_waits("whatsapp")
    clock.now += event_feed.WAITING_AT_MOST_S
    assert feed.now() == {"kind": "idle"}


def test_connection(feed: EventFeed, clock: Clock) -> None:
    feed.lost_cloud()
    clock.now += 5
    feed.lost_cloud()
    feed.reached_cloud()
    assert told(feed) == []
    feed.lost_cloud()
    lost_at = clock.now
    clock.now += 30
    feed.task_finished("j", "Prices", status="ok", seconds=1)
    feed.lost_cloud()
    feed.lost_cloud()
    clock.now += 60
    feed.reached_cloud()
    feed.reached_cloud()
    # Told late, with the moment it was lost.
    assert told(feed) == [("offline",), ("task", "Prices", 1), ("online",)]
    assert (feed.snapshot() or {})["events"][-1]["at"] == event_feed._iso(lost_at)


def _channels(**whatsapp: Any) -> dict[str, Any]:
    return {
        "channels": {"whatsapp": {"configured": True, "enabled": True, "linked": True, "running": True, **whatsapp}},
        "channelAccounts": {},
    }


def test_messenger_down_and_up(feed: EventFeed) -> None:
    feed.saw_channels(_channels(connected=True))
    feed.saw_channels(_channels(connected=False))
    feed.saw_channels(_channels(connected=True))
    assert told(feed) == []
    for connected in (False, False, False, True, True):
        feed.saw_channels(_channels(connected=connected))
    assert told(feed) == [("messenger_down", "whatsapp"), ("messenger_up", "whatsapp")]
    assert (feed.snapshot() or {})["messengers"] == [{"channel": "whatsapp", "connected": True}]
    feed.saw_channels(_channels(connected=False, linked=False, healthState="logged-out"))
    assert told(feed)[-1] == ("messenger_unlinked", "whatsapp")
    assert (feed.snapshot() or {})["messengers"] == []


@pytest.mark.parametrize(
    ("telegram", "account", "expected"),
    [
        pytest.param({"configured": True, "running": True}, {"connected": True}, True, id="connected"),
        pytest.param({"configured": True, "running": True}, {"connected": False}, False, id="not-connected"),
        pytest.param({"configured": True, "running": False, "lastError": "401"}, {}, False, id="does-not-run"),
        pytest.param({"configured": False, "running": False}, {}, None, id="not-set-up"),
        pytest.param({"configured": True, "running": False}, {"enabled": False}, None, id="switched-off"),
    ],
)
def test_telegram_has_its_line_only_when_it_is_connected_to_the_agent(
    feed: EventFeed, telegram: dict, account: dict, expected: bool | None
) -> None:
    feed.saw_channels({"channels": {"telegram": telegram}, "channelAccounts": {"telegram": [account]}})
    lines = [] if expected is None else [{"channel": "telegram", "connected": expected}]
    assert (feed.snapshot() or {})["messengers"] == lines


def _telegram(**account: Any) -> dict[str, Any]:
    telegram = {"configured": True, "enabled": True, **account}
    return {"channels": {"telegram": telegram}, "channelAccounts": {"telegram": [telegram]}}


#: As OpenClaw 2026.12.17 answers for a bot whose token was revoked.
REFUSED = {
    "running": False,
    "lifecycle": "blocked",
    "terminalDisconnect": True,
    "healthState": "terminal-disconnect",
    "lastError": "Telegram bot token unauthorized (getMe returned 401 from Telegram)",
}


def _reasons(feed: EventFeed) -> list[tuple[str, str | None]]:
    return [(event["kind"], event.get("reason")) for event in (feed.snapshot() or {})["events"]][::-1]


def test_a_refused_bot_token_is_named_until_the_bot_answers(feed: EventFeed) -> None:
    for _ in range(5):
        feed.saw_channels(_telegram(**REFUSED))
    assert (feed.snapshot() or {})["messengers"] == [
        {"channel": "telegram", "connected": False, "reason": "bot_token"}
    ]
    assert _reasons(feed) == [("messenger_down", "bot_token")]
    feed.saw_channels(_telegram(running=True, connected=True))
    assert (feed.snapshot() or {})["messengers"] == [{"channel": "telegram", "connected": True}]
    assert _reasons(feed) == [("messenger_down", "bot_token"), ("messenger_up", None)]


def test_a_token_refused_after_a_plain_loss_is_told_once(feed: EventFeed) -> None:
    lost = {"running": True, "connected": False}
    for account in (lost, lost, lost, REFUSED, REFUSED, lost, REFUSED):
        feed.saw_channels(_telegram(**account))
    assert _reasons(feed) == [("messenger_down", None), ("messenger_down", "bot_token")]


def test_only_telegram_is_told_to_have_a_bot_token(feed: EventFeed) -> None:
    for _ in range(3):
        feed.saw_channels(_channels(connected=False, terminalDisconnect=True))
    assert (feed.snapshot() or {})["messengers"] == [{"channel": "whatsapp", "connected": False}]
    assert _reasons(feed) == [("messenger_down", None)]


def test_the_reason_outlives_a_restart(tmp_path: Path) -> None:
    feed = EventFeed(path=tmp_path / "events.json")
    for _ in range(3):
        feed.saw_channels(_telegram(**REFUSED))
    asyncio.run(feed.save())
    assert _reasons(EventFeed(path=tmp_path / "events.json")) == [("messenger_down", "bot_token")]


def test_plan(feed: EventFeed) -> None:
    def chatgpt(state: str, until: str | None = None) -> dict[str, Any]:
        return {"provider": "chatgpt", "state": state, "resumes_at": until}

    until = "2026-12-25T14:09:35+00:00"
    for status in (None, chatgpt("connected"), chatgpt("connected"), chatgpt("limit_reached", until)):
        feed.saw_plan(status)
    for status in (chatgpt("connected"), chatgpt("signed_out"), None):
        feed.saw_plan(status)
    assert told(feed) == [
        ("plan", "chatgpt"),
        ("limit", "chatgpt", until),
        ("limit_over", "chatgpt"),
        ("plan_signed_out", "chatgpt"),
        ("plan",),
    ]


def test_a_used_up_plan_holds_the_agent_until_it_is_reset(
    feed: EventFeed, clock: Clock, make_row: Callable[..., dict]
) -> None:
    def claude(state: str, until: str | None = None) -> dict[str, Any]:
        return {"provider": "claude", "state": state, "resumes_at": until}

    until = "2026-12-25T14:09:35+00:00"
    feed.saw_openclaw("running")
    feed.saw_sessions([make_row()])
    feed.saw_plan(claude("limit_reached", until))
    assert feed.now() == {"kind": "limit", "until": until}
    feed.saw_plan(claude("limit_reached"))
    assert feed.now() == {"kind": "limit"}
    feed.saw_plan(claude("limit_reached", until))
    # Reset, and the plan monitor has not looked again yet.
    clock.now += 24 * 3600
    assert (feed.now() or {})["kind"] == "chat"
    feed.saw_plan(claude("connected"))
    feed.saw_sessions([])
    assert feed.now() == {"kind": "idle"}


def test_openclaw_starts_and_stops(feed: EventFeed, clock: Clock) -> None:
    for status in ("stopped", "starting", "running", "running", "error", "error", "running"):
        feed.saw_openclaw(status)
    assert told(feed) == [("started",), ("failed",), ("started",)]


def test_the_list_and_its_memory_stay_short(feed: EventFeed, clock: Clock) -> None:
    for number in range(MAX_EVENTS + 50):
        feed.task_started(f"j{number}", "x" * 5000)
        feed.task_finished(f"other{number}", "x" * 5000, status="ok", seconds=1)
    events = (feed.snapshot() or {})["events"]
    assert len(events) == MAX_EVENTS
    assert len(events[0]["name"]) == event_feed.MAX_TEXT
    assert len(feed._tasks) == event_feed.MAX_TASKS
    clock.now += event_feed.KEEP_SECONDS + 1
    assert (feed.snapshot() or {})["events"] == []


# ---- the feed must not cost the agent anything ----


@pytest.mark.parametrize(
    "tell",
    [
        pytest.param(lambda f: f.saw_sessions([{"key": CHAT, "endedAt": 1e30}, 7]), id="sessions"),
        pytest.param(lambda f: f.saw_sessions("no rows"), id="sessions-text"),
        pytest.param(lambda f: f.saw_channels({"channels": {"whatsapp": 3}, "channelAccounts": 5}), id="channels"),
        pytest.param(lambda f: f.saw_plan("nonsense"), id="plan"),
        pytest.param(lambda f: f.task_started([], object()), id="task"),
        pytest.param(lambda f: f.task_finished("j", 5, status=7, seconds="x"), id="task-end"),
    ],
)
def test_nonsense_fails_nobody(feed: EventFeed, tell: Callable[[EventFeed], object]) -> None:
    tell(feed)
    feed.saw_openclaw("running")
    feed.saw_sessions([])
    assert feed.now() == {"kind": "idle"}
    assert told(feed)[-1] == ("started",)


def test_a_fault_is_logged_once(feed: EventFeed, monkeypatch: pytest.MonkeyPatch) -> None:
    lines: list[str] = []
    monkeypatch.setattr(event_feed._log, "warning", lambda name, **_: lines.append(name), raising=False)
    for _ in range(100):
        feed.saw_sessions("no rows")  # type: ignore[arg-type]
    assert lines == ["event_feed_failed"]


def test_it_is_cheap(feed: EventFeed, make_row: Callable[..., dict]) -> None:
    """Two hundred sessions, the most the ping reads: well under the ping's own few milliseconds."""
    rows = [make_row(f"{CHAT}{n}", ended=27) for n in range(200)]
    feed.saw_sessions(rows)
    began = time.perf_counter()
    for _ in range(100):
        feed.saw_sessions(rows)
    assert (time.perf_counter() - began) / 100 < 0.01


async def test_it_comes_back_after_a_restart(tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch) -> None:
    path = tmp_path / "events.json"
    first = EventFeed(path, clock=clock)
    first.saw_openclaw("running")
    clock.now += 60
    await first.close()
    assert told(EventFeed(path, clock=clock)) == [("started",), ("stopped",)]
    monkeypatch.setattr(event_feed, "__version__", "99.0.0")
    assert told(EventFeed(path, clock=clock)) == [("started",), ("stopped",), ("updated", "99.0.0")]


async def test_the_first_start_is_not_an_update(tmp_path: Path, clock: Clock) -> None:
    path = tmp_path / "events.json"
    feed = EventFeed(path, clock=clock)
    assert told(feed) == []
    await feed.save()
    assert json.loads(path.read_text())["events"] == []


@pytest.mark.parametrize(
    "content",
    [
        pytest.param(b"{", id="cut-off"),
        pytest.param(b"\xff\xfe\x00", id="not-text"),
        pytest.param(b"[]", id="another-shape"),
        pytest.param(b'{"events": [{"kind": "chat", "at": "yesterday"}, 5]}', id="bad-events"),
        pytest.param(b" " * (event_feed.MAX_FILE_BYTES + 1), id="too-large"),
    ],
)
async def test_a_damaged_file_is_an_empty_list(tmp_path: Path, clock: Clock, content: bytes) -> None:
    path = tmp_path / "events.json"
    path.write_bytes(content)
    feed = EventFeed(path, clock=clock)
    feed.saw_openclaw("running")
    assert told(feed) == [("started",)]
    await feed.save()
    assert told(EventFeed(path, clock=clock)) == [("started",)]


async def test_a_full_disk_costs_only_the_file(tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch) -> None:
    writes: list[Path] = []

    def full(path: Path, _payload: dict) -> None:
        writes.append(path)
        raise OSError(28, "No space left on device")

    feed = EventFeed(tmp_path / "events.json", clock=clock)
    monkeypatch.setattr(event_feed, "atomic_write_json", full)
    feed.saw_openclaw("running")
    await feed.save()
    await feed.save()
    assert len(writes) == 2
    assert told(feed) == [("started",)]


async def test_nothing_new_writes_nothing(tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch) -> None:
    feed = EventFeed(tmp_path / "events.json", clock=clock)
    feed.saw_openclaw("running")
    await feed.save()
    monkeypatch.setattr(event_feed, "atomic_write_json", lambda *_: pytest.fail("written"))
    feed.saw_sessions([])
    feed.reached_cloud()
    await feed.save()


async def test_going_down_does_not_wait_for_a_slow_disk(
    tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch
) -> None:
    feed = EventFeed(tmp_path / "events.json", clock=clock)
    monkeypatch.setattr(event_feed, "atomic_write_json", lambda *_: time.sleep(0.6))
    monkeypatch.setattr(event_feed, "CLOSE_TIMEOUT_S", 0.05)
    feed.saw_openclaw("running")
    began = time.perf_counter()
    await feed.close()
    assert time.perf_counter() - began < 0.4


async def test_the_disk_is_written_while_the_agent_goes_on(
    tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch
) -> None:
    feed = EventFeed(tmp_path / "events.json", clock=clock)
    monkeypatch.setattr(event_feed, "atomic_write_json", lambda *_: time.sleep(0.3))
    feed.saw_openclaw("running")
    saving = asyncio.create_task(feed.save())
    began = time.perf_counter()
    await asyncio.sleep(0.01)
    assert time.perf_counter() - began < 0.2
    assert not saving.done()
    await saving
