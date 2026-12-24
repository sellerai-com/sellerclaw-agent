"""``/activity``: what the desktop program asks before it replaces the container."""

from __future__ import annotations

from collections.abc import Awaitable, Callable, Iterator
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any
from uuid import uuid4

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from openclaw_diagnostics.gateway import GatewayError, GatewayUnreachableError

import sellerclaw_agent.server.activity_routes as routes
from sellerclaw_agent.cloud.active_work import ActiveWork, Busy, Held, WorkReason
from sellerclaw_agent.cloud.agent_activity import AgentActivityProbe
from sellerclaw_agent.server.local_api_key import reset_local_api_key_cache
from sellerclaw_agent.server.runtime_registry import EdgeRuntimeRegistry, install_runtime_registry

pytestmark = pytest.mark.unit

_AUTH = {"Authorization": "Bearer local"}
_EXPIRES = datetime(2026, 12, 24, 11, 11, 48, 730000, tzinfo=UTC)
_UNREACHABLE = GatewayUnreachableError("gateway unreachable at ws://127.0.0.1:7789")


class _FakeManager:
    def __init__(self, status: str = "running", error: str | None = None) -> None:
        self.status, self.error = status, error

    def probe_openclaw_status(self) -> tuple[str, str | None]:
        return self.status, self.error


class _FakeWork:
    """OpenClaw's answers; an exception is raised instead of returned."""

    def __init__(self, *, reasons: tuple[WorkReason, ...] = (), next_run: datetime | None = None) -> None:
        self.active: ActiveWork | GatewayError = ActiveWork(reasons=reasons, next_scheduled_run_at=next_run)
        self.running: list[dict[str, Any]] | None = []
        self.held: Held | Busy | GatewayError = Held(suspension_id="s-1", expires_at=_EXPIRES)
        self.release_error: GatewayError | None = None
        self.log: list[str] = []

    async def sessions(self) -> AgentActivityProbe:
        return AgentActivityProbe(
            state="idle",
            last_event_at=None,
            idle_seconds=312.4,
            sessions_total=1,
            sessions_active=0,
            agents={},
            latest=None,
            recent_errors=[],
            log_errors=[],
            error=None if self.running is not None else "gateway_error: sessions.list timed out after 15s",
            running_sessions=self.running,
        )

    async def read(self) -> ActiveWork:
        self.log.append("read")
        if isinstance(self.active, GatewayError):
            raise self.active
        return self.active

    async def hold(self) -> Held | Busy:
        self.log.append("hold")
        if isinstance(self.held, GatewayError):
            raise self.held
        return self.held

    async def release(self, suspension_id: str) -> None:
        self.log.append(f"release {suspension_id}")
        if self.release_error is not None:
            raise self.release_error


@pytest.fixture(autouse=True)
def _local_key(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[None]:
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.setenv("SELLERCLAW_LOCAL_API_KEY", "local")
    reset_local_api_key_cache()
    yield
    install_runtime_registry(None)
    reset_local_api_key_cache()


@pytest.fixture()
def make_client() -> Callable[..., TestClient]:
    def make(
        work: _FakeWork,
        *,
        manager: _FakeManager | None = None,
        keep: Callable[[], Awaitable[None]] | None = None,
    ) -> TestClient:
        async def saved() -> None:
            work.log.append("keep sign-ins")

        app = FastAPI()
        app.include_router(routes.router)
        app.dependency_overrides[routes._work] = lambda: work
        app.dependency_overrides[routes._manager] = lambda: manager or _FakeManager()
        app.dependency_overrides[routes._keep_sign_ins] = lambda: keep or saved
        return TestClient(app, headers=_AUTH)

    return make


def _command_in_progress() -> None:
    registry = EdgeRuntimeRegistry()
    registry.mark_executor_command(command_id=uuid4())
    install_runtime_registry(registry)


# --- GET /activity ------------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("method", "path"), [("GET", "/activity"), ("POST", "/activity/pause"), ("POST", "/activity/resume")]
)
def test_needs_the_local_key(make_client: Callable[..., TestClient], method: str, path: str) -> None:
    client = make_client(_FakeWork())
    del client.headers["Authorization"]
    assert client.request(method, path, json={"suspension_id": "s-1"}).status_code == 401


def test_idle(make_client: Callable[..., TestClient]) -> None:
    due = datetime.now(UTC).replace(microsecond=0) + timedelta(hours=2)
    response = make_client(_FakeWork(next_run=due)).get("/activity")
    assert response.status_code == 200
    assert response.json() == {
        "state": "idle",
        "safe_to_update": True,
        "reasons": [],
        "running": [],
        "idle_seconds": 312.4,
        "next_scheduled_run_at": due.isoformat().replace("+00:00", "Z"),
        "error": None,
    }


def test_busy(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork(reasons=(WorkReason("agent-run", 1),))
    work.running = [{"session_key": "agent:scout:main", "agent_id": "scout", "age_seconds": None}]
    body = make_client(work).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("busy", False)
    assert body["reasons"] == [{"kind": "agent-run", "count": 1}]
    assert body["running"] == [{"session_key": "agent:scout:main", "agent_id": "scout", "age_seconds": None}]


def test_a_running_chat_is_busy_even_if_the_gateway_counts_nothing(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.running = [{"session_key": "agent:scout:main", "agent_id": "scout", "age_seconds": 3.0}]
    body = make_client(work).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("busy", False)
    assert body["reasons"] == [{"kind": "session-run", "count": 1}]


@pytest.mark.parametrize(
    ("due_in", "safe"),
    [
        pytest.param(timedelta(minutes=9), False, id="about-to-start"),
        pytest.param(timedelta(minutes=-2), False, id="starting-late"),
        pytest.param(timedelta(minutes=11), True, id="later"),
        pytest.param(timedelta(hours=-3), True, id="missed-long-ago"),
    ],
)
def test_a_scheduled_run_close_by_holds_an_update_back(
    make_client: Callable[..., TestClient], due_in: timedelta, safe: bool
) -> None:
    body = make_client(_FakeWork(next_run=datetime.now(UTC) + due_in)).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("idle", safe)


@pytest.mark.parametrize("status", ["running", "stopped", "starting"])
def test_a_cloud_command_in_progress_is_busy(make_client: Callable[..., TestClient], status: str) -> None:
    """Also while OpenClaw is down: a stop still saves the sign-ins, a start is on its way."""
    _command_in_progress()
    body = make_client(_FakeWork(), manager=_FakeManager(status)).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("busy", False)
    assert body["reasons"] == [{"kind": "command", "count": 1}]


@pytest.mark.parametrize(
    ("status", "state", "safe", "running"),
    [("stopped", "stopped", True, []), ("starting", "starting", False, None)],
)
def test_openclaw_that_is_not_up_is_not_asked(
    make_client: Callable[..., TestClient], status: str, state: str, safe: bool, running: list[Any] | None
) -> None:
    work = _FakeWork()
    body = make_client(work, manager=_FakeManager(status)).get("/activity").json()
    assert (body["state"], body["safe_to_update"], body["running"]) == (state, safe, running)
    assert work.log == []


def test_a_crashed_openclaw_is_stopped(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.active = _UNREACHABLE
    manager = _FakeManager("error", "openclaw FATAL Exited too quickly")
    body = make_client(work, manager=manager).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("stopped", True)
    assert body["error"] == "openclaw FATAL Exited too quickly"


def test_a_supervisor_hiccup_does_not_hide_running_work(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork(reasons=(WorkReason("cron-run", 1),))
    body = make_client(work, manager=_FakeManager("error", "timed out")).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("busy", False)


@pytest.mark.parametrize("error", [GatewayError("cron.status timed out after 15s"), _UNREACHABLE])
def test_a_silent_gateway_is_unknown_never_idle(
    make_client: Callable[..., TestClient], error: GatewayError
) -> None:
    work = _FakeWork()
    work.active = error
    body = make_client(work).get("/activity").json()
    assert (body["state"], body["safe_to_update"], body["running"]) == ("unknown", False, None)
    assert body["error"] == str(error)


def test_unknown_chats_are_unknown_never_idle(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.running = None
    body = make_client(work).get("/activity").json()
    assert (body["state"], body["safe_to_update"]) == ("unknown", False)


# --- POST /activity/pause, /resume --------------------------------------------------------------


@pytest.mark.parametrize("status", ["running", "starting"])
def test_pause_saves_the_sign_ins_then_holds(make_client: Callable[..., TestClient], status: str) -> None:
    work = _FakeWork()
    response = make_client(work, manager=_FakeManager(status)).post("/activity/pause")
    assert response.status_code == 200
    assert response.json() == {
        "status": "ready",
        "suspension_id": "s-1",
        "expires_at": "2026-12-24T11:11:48.730000Z",
    }
    assert work.log == ["read", "keep sign-ins", "hold"]


def test_pause_again_renews_the_hold(make_client: Callable[..., TestClient]) -> None:
    """A held OpenClaw refuses questions; its sign-ins were saved by the first pause."""
    work = _FakeWork()
    work.active = GatewayError("gateway.restart.preflight failed: UNAVAILABLE")
    assert make_client(work, manager=_FakeManager("starting")).post("/activity/pause").json()["status"] == "ready"
    assert work.log == ["read", "hold"]


def test_pause_is_refused_while_the_agent_works(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork(reasons=(WorkReason("cron-run", 1),))
    assert make_client(work).post("/activity/pause").json() == {
        "status": "busy",
        "reasons": [{"kind": "cron-run", "count": 1}],
        "retry_after_seconds": 20,
    }
    assert work.log == ["read"]


@pytest.mark.parametrize("due_in", [timedelta(seconds=30), timedelta(minutes=9), timedelta(minutes=-2)])
def test_a_task_due_soon_does_not_refuse_a_pause(make_client: Callable[..., TestClient], due_in: timedelta) -> None:
    """A task repeated every ten minutes is always due soon; only work that runs holds a pause back."""
    work = _FakeWork(next_run=datetime.now(UTC) + due_in)
    assert make_client(work).post("/activity/pause").json()["status"] == "ready"


def test_work_that_starts_while_the_sign_ins_are_saved_wins(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.held = Busy((WorkReason("reply", 1),))
    body = make_client(work).post("/activity/pause").json()
    assert (body["status"], body["reasons"]) == ("busy", [{"kind": "reply", "count": 1}])


def test_pause_is_refused_during_a_cloud_command(make_client: Callable[..., TestClient]) -> None:
    _command_in_progress()
    body = make_client(_FakeWork()).post("/activity/pause").json()
    assert (body["status"], body["reasons"]) == ("busy", [{"kind": "command", "count": 1}])


@pytest.mark.parametrize("manager", [_FakeManager("stopped"), _FakeManager("error", "FATAL")])
def test_nothing_to_pause(make_client: Callable[..., TestClient], manager: _FakeManager) -> None:
    work = _FakeWork()
    work.active = work.held = _UNREACHABLE
    assert make_client(work, manager=manager).post("/activity/pause").json() == {"status": "stopped"}


def test_pause_says_when_openclaw_does_not_answer(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.active = work.held = _UNREACHABLE
    assert make_client(work).post("/activity/pause").json() == {"status": "unknown", "error": str(_UNREACHABLE)}


def test_sign_ins_that_cannot_be_saved_do_not_stop_the_pause(make_client: Callable[..., TestClient]) -> None:
    async def fail() -> None:
        raise RuntimeError("cloud unavailable")

    assert make_client(_FakeWork(), keep=fail).post("/activity/pause").json()["status"] == "ready"


def test_resume(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    response = make_client(work).post("/activity/resume", json={"suspension_id": "s-1"})
    assert (response.status_code, response.json()) == (200, {"status": "running"})
    assert work.log == ["release s-1"]


def test_resume_reports_a_gateway_that_does_not_answer(make_client: Callable[..., TestClient]) -> None:
    work = _FakeWork()
    work.release_error = _UNREACHABLE
    response = make_client(work).post("/activity/resume", json={"suspension_id": "s-1"})
    assert response.status_code == 502
    assert response.json()["detail"]["code"] == "gateway_error"
