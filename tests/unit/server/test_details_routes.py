from __future__ import annotations

import asyncio
import json
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import pytest
import sellerclaw_agent.server.details_routes as details_routes
from fastapi import FastAPI
from fastapi.testclient import TestClient
from openclaw_diagnostics.gateway import GatewayError
from sellerclaw_agent.cloud.exceptions import CloudAuthError, CloudConnectionError
from sellerclaw_agent.server.details_routes import CREDITS_TTL_S, NEXT_TASK_TTL_S, Credits, CreditsLeft, Schedule
from sellerclaw_agent.server.event_feed import EventFeed, get_event_feed
from sellerclaw_agent.server.secrets_store import reset_secrets_cache
from sellerclaw_agent.server.storage import ManifestStorage

pytestmark = pytest.mark.unit

LOCAL = {"Authorization": "Bearer local"}
HOOKS = {"Authorization": "Bearer hooks-secret"}


class _Gateway:
    def __init__(self, answer: Any) -> None:
        self.answer = answer
        self.calls: list[str] = []

    async def call(self, method: str, params: dict[str, Any] | None = None, *, timeout: float | None = None) -> Any:
        self.calls.append(method)
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer

    @asynccontextmanager
    async def open(self) -> AsyncIterator[_Gateway]:
        yield self


def _overview(**said: Any) -> dict[str, Any]:
    """As ``GET /agent/billing/overview`` answers."""
    period = {"credit_limit": "10000.0000", "balance": "6562.6884", "period_end": "2027-01-05T14:43:08Z"}
    balance = {"subscription_state": "active", "subscription_ends_at": None, "active_period": period}
    return {"balance": {**balance, **said}, "in_app_offers": True}


class _Cloud:
    def __init__(self, answer: Any) -> None:
        self.answer = answer
        self.asked = 0

    async def ask(self) -> Any:
        self.asked += 1
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer


async def _told(cloud: _Cloud) -> Credits | None:
    left = CreditsLeft(ask=cloud.ask)
    assert left.last() is None
    await asyncio.sleep(0)
    return left.last()


def _job(name: str, at: int, key: str | None = "sellerclaw:job:1", **extra: Any) -> dict[str, Any]:
    return {"id": name, "name": name, "enabled": True, "declarationKey": key, "state": {"nextRunAtMs": at}, **extra}


@pytest.fixture()
def feed() -> EventFeed:
    return EventFeed()


@pytest.fixture()
def gateway() -> _Gateway:
    jobs = [
        _job("Memory Dreaming Promotion", 1_798_254_000_000, "memory-core:memory-dreaming"),
        _job("Weekly finance", 1_798_437_600_000),
        _job("What needs you today", 1_798_261_200_000),
        _job("Switched off", 1_798_200_000_000, enabled=False),
    ]
    return _Gateway({"jobs": jobs})


@pytest.fixture()
def cloud() -> _Cloud:
    return _Cloud(_overview())


@pytest.fixture()
def client(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, feed: EventFeed, gateway: _Gateway, cloud: _Cloud
) -> Iterator[TestClient]:
    reset_secrets_cache()
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.setattr("sellerclaw_agent.server.local_api_key.get_local_api_key", lambda _dir: "local")
    monkeypatch.setattr("sellerclaw_agent.server.deps.get_local_api_key", lambda _dir: "local")
    ManifestStorage(tmp_path).save({"user_id": "11111111-1111-4111-8111-111111111111"})
    (tmp_path / "secrets.json").write_text(
        json.dumps({"local_api_key": "local", "gateway_token": "gw", "hooks_token": "hooks-secret"}), encoding="utf-8"
    )
    schedule = Schedule(gateway=gateway.open)
    app = FastAPI()
    app.include_router(details_routes.router)
    app.include_router(details_routes.plugin_router)
    app.dependency_overrides[get_event_feed] = lambda: feed
    app.dependency_overrides[details_routes._get_schedule] = lambda: schedule
    credits_left = CreditsLeft(ask=cloud.ask)
    app.dependency_overrides[details_routes._get_credits] = lambda: credits_left
    with TestClient(app) as running:
        yield running


def test_details(client: TestClient, feed: EventFeed, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OPENCLAW_VERSION", "2026.12.17")
    feed.saw_openclaw("running")
    feed.saw_sessions([])
    said = client.get("/details", headers=LOCAL).json()
    assert said["now"] == {"kind": "idle"}
    assert [event["kind"] for event in said["events"]] == ["started"]
    assert said["up_since"] is not None
    assert said["plan"] is None
    assert said["openclaw_version"] == "2026.12.17"
    # OpenClaw's own housekeeping comes earlier and is not the owner's.
    assert said["next_task"] == {"name": "What needs you today", "at": "2026-12-26T05:00:00Z"}


@pytest.mark.parametrize(
    "answer",
    [
        pytest.param(GatewayError("busy"), id="refused"),
        pytest.param(TimeoutError(), id="too-slow"),
        pytest.param({"jobs": []}, id="no-tasks"),
        pytest.param({"jobs": [{"id": "1", "name": "x", "state": 5}, 7]}, id="another-shape"),
        pytest.param("nonsense", id="nonsense"),
    ],
)
def test_no_next_task_and_the_rest_is_there(client: TestClient, gateway: _Gateway, answer: Any) -> None:
    gateway.answer = answer
    response = client.get("/details", headers=LOCAL)
    assert response.status_code == 200
    assert response.json()["next_task"] is None


async def test_the_schedule_is_asked_now_and_then(gateway: _Gateway) -> None:
    now = [100.0]
    schedule = Schedule(gateway=gateway.open, clock=lambda: now[0])
    for _ in range(5):
        await schedule.next_task()
    assert gateway.calls == ["cron.list"]
    now[0] += NEXT_TASK_TTL_S
    await schedule.next_task()
    assert gateway.calls == ["cron.list"] * 2


def test_credits_are_told_to_an_agent_that_works_on_them(
    client: TestClient, cloud: _Cloud, monkeypatch: pytest.MonkeyPatch
) -> None:
    client.get("/details", headers=LOCAL)
    said = client.get("/details", headers=LOCAL).json()
    observed_at = datetime.fromisoformat(said["credits"].pop("observed_at"))
    assert abs((datetime.now(tz=UTC) - observed_at).total_seconds()) < 60
    assert said["credits"] == {"left": 6562.6884, "renews_at": "2027-01-05T14:43:08Z"}
    assert cloud.asked == 1

    class _Monitor:
        def latest_payload(self) -> dict[str, Any]:
            return {"provider": "claude", "state": "connected", "windows": []}

    monkeypatch.setattr(details_routes, "get_ai_subscription_monitor", _Monitor)
    said = client.get("/details", headers=LOCAL).json()
    assert said["credits"] is None
    assert said["plan"]["provider"] == "claude"


@pytest.mark.parametrize(
    "said",
    [
        pytest.param({"subscription_ends_at": "2027-01-05T14:43:08Z"}, id="the-plan-ends"),
        pytest.param({"subscription_state": "trial"}, id="a-trial"),
        pytest.param({"active_period": {"balance": "6562.6884", "period_end": None}}, id="no-date"),
    ],
)
async def test_new_credits_are_promised_only_by_a_plan_that_goes_on(said: dict[str, Any]) -> None:
    told = await _told(_Cloud(_overview(**said)))
    assert told is not None
    assert (told.left, told.renews_at) == (6562.6884, None)


@pytest.mark.parametrize(
    "answer",
    [
        pytest.param(CloudConnectionError("no network"), id="no-network"),
        pytest.param(CloudAuthError("signed out"), id="signed-out"),
        pytest.param(None, id="refused"),
        pytest.param(_overview(active_period=None), id="no-plan"),
        pytest.param(_overview(active_period={"balance": "many"}), id="not-a-number"),
        pytest.param(_overview(active_period={"balance": "NaN"}), id="nan"),
        pytest.param({"balance": 5}, id="another-shape"),
    ],
)
async def test_no_credits_when_the_cloud_does_not_say(answer: Any) -> None:
    assert await _told(_Cloud(answer)) is None


async def test_the_cloud_is_asked_once_a_minute_and_never_waited_for() -> None:
    now, cloud = [100.0], _Cloud(_overview())
    left = CreditsLeft(ask=cloud.ask, clock=lambda: now[0])
    for _ in range(5):
        left.last()
        await asyncio.sleep(0)
    assert cloud.asked == 1
    now[0] += CREDITS_TTL_S
    assert left.last() is not None
    await asyncio.sleep(0)
    assert cloud.asked == 2
    # The screen was closed for long: what it said then is not shown as today's.
    now[0] += 10 * CREDITS_TTL_S
    assert left.last() is None


def test_notes_of_the_plugin(client: TestClient, feed: EventFeed) -> None:
    feed.saw_openclaw("running")
    feed.saw_sessions([])

    def tell(**note: Any) -> dict[str, Any] | None:
        assert client.post("/internal/openclaw/notes", headers=HOOKS, json=note).status_code == 204
        return feed.now()

    assert (tell(kind="message_waits", channel="whatsapp") or {})["kind"] == "waiting"
    assert tell(kind="message_through") == {"kind": "idle"}
    assert (tell(kind="task_started", job_id="j", name="Prices") or {})["name"] == "Prices"
    assert tell(kind="task_finished", job_id="j", name="Prices", status="ok", seconds=12.4) == {"kind": "idle"}
    tell(kind="message_refused")
    kinds = [event["kind"] for event in (feed.snapshot() or {})["events"]]
    assert sorted(kinds) == ["chat_failed", "started", "task", "waiting"]


@pytest.mark.parametrize(
    ("method", "path", "headers", "status"),
    [
        pytest.param("GET", "/details", {}, 401, id="details-without-key"),
        pytest.param("GET", "/details", HOOKS, 401, id="details-with-the-plugins-token"),
        pytest.param("POST", "/internal/openclaw/notes", LOCAL, 401, id="notes-with-the-local-key"),
    ],
)
def test_who_may(client: TestClient, method: str, path: str, headers: dict[str, str], status: int) -> None:
    assert client.request(method, path, headers=headers, json={"kind": "message_through"}).status_code == status
