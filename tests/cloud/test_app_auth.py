from __future__ import annotations

import os
from collections.abc import Generator
from pathlib import Path
from typing import Any
from unittest.mock import AsyncMock, MagicMock
from uuid import UUID

import pytest
from fastapi.testclient import TestClient
from sellerclaw_agent.cloud.auth_client import AgentAuthResult, DeviceCodeResult, DeviceTokenPollResult
from sellerclaw_agent.cloud.connection_state import EdgeSessionStorage
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.cron_standby import get_cron_standby
from sellerclaw_agent.cloud.exceptions import CloudAuthError, CloudConnectionError
from sellerclaw_agent.cloud.service import CloudAuthService
from sellerclaw_agent.server import account_change
from sellerclaw_agent.server.app import (
    _saved_before_this_sign_in,
    app,
    get_cloud_auth_service,
    get_openclaw_manager,
)
from sellerclaw_agent.server.local_api_key import reset_local_api_key_cache
from sellerclaw_agent.server.runtime_registry import EdgeRuntimeRegistry, install_runtime_registry
from sellerclaw_agent.server.storage import ManifestStorage

pytestmark = pytest.mark.unit

_AUTH_HEADERS = {"Authorization": "Bearer test-local-api-key-app-auth"}


@pytest.fixture(autouse=True)
def _app_auth_runtime_env(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Lifespan loads local API key from ``SELLERCLAW_DATA_DIR`` — keep it writable in tests."""
    reset_local_api_key_cache()
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path))
    monkeypatch.setenv("SELLERCLAW_EDGE_PING", "0")
    monkeypatch.setenv("SELLERCLAW_LOCAL_API_KEY", "test-local-api-key-app-auth")


class _FakeAuthClientOk:
    async def login(self, *, email: str, password: str) -> AgentAuthResult:
        _ = email, password
        return AgentAuthResult(
            agent_token="sca_access",
            user_id=UUID("35922ddf-4020-5179-b163-3d90bcb86b00"),
            user_email="u@example.com",
            user_name="User",
        )

    async def request_device_code(self) -> DeviceCodeResult:
        return DeviceCodeResult(
            device_code="dc1",
            user_code="ABCD-EFGH",
            verification_uri="https://app.example/auth/device?code=ABCD-EFGH",
            expires_in=900,
            interval=5,
        )

    async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
        _ = device_code
        return DeviceTokenPollResult(pending=True, error=None, auth=None)


class _FakeAuthClientAuthError:
    async def login(self, *, email: str, password: str) -> AgentAuthResult:
        _ = email, password
        raise CloudAuthError("Invalid credentials", status_code=400)

    async def request_device_code(self) -> DeviceCodeResult:
        raise CloudAuthError("nope", status_code=400)

    async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
        _ = device_code
        raise CloudAuthError("nope", status_code=400)


class _FakeAuthClientConnectionError:
    async def login(self, *, email: str, password: str) -> AgentAuthResult:
        _ = email, password
        raise CloudConnectionError("upstream down")

    async def request_device_code(self) -> DeviceCodeResult:
        raise CloudConnectionError("upstream down")

    async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
        _ = device_code
        raise CloudConnectionError("upstream down")


@pytest.fixture
def _override_service_ok(tmp_path: Path) -> Generator[None, None, None]:
    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=_FakeAuthClientOk(),
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    yield
    app.dependency_overrides.clear()


@pytest.mark.usefixtures("_override_service_ok")
def test_auth_connect_status_disconnect(monkeypatch: pytest.MonkeyPatch) -> None:
    mock_instance = MagicMock()
    mock_instance.disconnect = AsyncMock()
    monkeypatch.setattr(
        "sellerclaw_agent.cloud.service.SellerClawConnectionClient",
        MagicMock(return_value=mock_instance),
    )
    with TestClient(app) as client:
        r = client.post(
            "/auth/connect",
            json={"email": "u@example.com", "password": "secret"},
            headers=_AUTH_HEADERS,
        )
        assert r.status_code == 200
        body = r.json()
        assert body["connected"] is True
        assert body["user_email"] == "u@example.com"
        assert body["user_id"] == "35922ddf-4020-5179-b163-3d90bcb86b00"

        s = client.get("/auth/status", headers=_AUTH_HEADERS)
        assert s.status_code == 200
        assert s.json()["connected"] is True

        d = client.post("/auth/disconnect", headers=_AUTH_HEADERS)
        assert d.status_code == 200
        assert d.json()["status"] == "ok"

        s2 = client.get("/auth/status", headers=_AUTH_HEADERS)
        assert s2.json()["connected"] is False


def test_auth_connect_returns_401_on_cloud_auth_error(tmp_path: Path) -> None:
    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=_FakeAuthClientAuthError(),
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    try:
        with TestClient(app) as client:
            r = client.post(
                "/auth/connect",
                json={"email": "u@example.com", "password": "bad"},
                headers=_AUTH_HEADERS,
            )
            assert r.status_code == 401
            assert "Invalid credentials" in r.json()["detail"]
    finally:
        app.dependency_overrides.clear()


def test_auth_connect_returns_502_on_cloud_connection_error(tmp_path: Path) -> None:
    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=_FakeAuthClientConnectionError(),
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    try:
        with TestClient(app) as client:
            r = client.post(
                "/auth/connect",
                json={"email": "u@example.com", "password": "x"},
                headers=_AUTH_HEADERS,
            )
            assert r.status_code == 502
            assert "upstream down" in r.json()["detail"]
    finally:
        app.dependency_overrides.clear()


@pytest.mark.usefixtures("_override_service_ok")
def test_auth_device_start_returns_codes(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("SELLERCLAW_WEB_URL", "http://my-web:5173")
    with TestClient(app) as client:
        r = client.post("/auth/device/start", headers=_AUTH_HEADERS)
        assert r.status_code == 200
        body = r.json()
        assert body["device_code"] == "dc1"
        assert body["user_code"] == "ABCD-EFGH"
        assert body["verification_uri"] == "http://my-web:5173/auth/device?code=ABCD-EFGH"


def test_auth_device_poll_pending_then_completed(tmp_path: Path) -> None:
    uid = UUID("35922ddf-4020-5179-b163-3d90bcb86b00")

    class _PollFake(_FakeAuthClientOk):
        def __init__(self) -> None:
            self._n = 0

        async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
            _ = device_code
            self._n += 1
            if self._n == 1:
                return DeviceTokenPollResult(pending=True, error=None, auth=None)
            return DeviceTokenPollResult(
                pending=False,
                error=None,
                auth=AgentAuthResult(
                    agent_token="sca_dev",
                    user_id=uid,
                    user_email="u@example.com",
                    user_name="User",
                ),
            )

    poll_fake = _PollFake()

    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=poll_fake,
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    try:
        with TestClient(app) as client:
            p1 = client.get("/auth/device/poll", params={"device_code": "dc"}, headers=_AUTH_HEADERS)
            assert p1.status_code == 200
            assert p1.json()["status"] == "pending"

            p2 = client.get("/auth/device/poll", params={"device_code": "dc"}, headers=_AUTH_HEADERS)
            assert p2.status_code == 200
            assert p2.json()["status"] == "completed"
            assert p2.json()["auth"]["connected"] is True
            assert p2.json()["auth"]["user_email"] == "u@example.com"
    finally:
        app.dependency_overrides.clear()


def test_auth_device_poll_returns_400_on_authorization_invalid(tmp_path: Path) -> None:
    class _Terminal(_FakeAuthClientOk):
        async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
            _ = device_code
            return DeviceTokenPollResult(pending=False, error="authorization_invalid", auth=None)

    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=_Terminal(),
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    try:
        with TestClient(app) as client:
            r = client.get("/auth/device/poll", params={"device_code": "x"}, headers=_AUTH_HEADERS)
            assert r.status_code == 400
            assert "authorization_invalid" in r.json()["detail"]
    finally:
        app.dependency_overrides.clear()


def test_auth_device_poll_returns_502_on_cloud_error(tmp_path: Path) -> None:
    class _Err(_FakeAuthClientOk):
        async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
            _ = device_code
            return DeviceTokenPollResult(pending=False, error="invalid_device_code", auth=None)

    def _factory() -> CloudAuthService:
        return CloudAuthService(
            auth_client=_Err(),
            credentials_storage=CredentialsStorage(tmp_path),
            session_storage=EdgeSessionStorage(tmp_path),
        )

    app.dependency_overrides[get_cloud_auth_service] = _factory
    try:
        with TestClient(app) as client:
            r = client.get("/auth/device/poll", params={"device_code": "x"}, headers=_AUTH_HEADERS)
            assert r.status_code == 502
            assert "invalid_device_code" in r.json()["detail"]
    finally:
        app.dependency_overrides.clear()


# --- POST /auth/token: a sign-in the desktop program made ------------------------------------------

_SIGN_IN = {
    "agent_token": "sca_desktop-Token_1",
    "user_id": "35922ddf-4020-5179-b163-3d90bcb86b00",
    "user_email": "u@example.com",
    "user_name": "User",
}


@pytest.fixture
def openclaw_manager() -> MagicMock:
    manager = MagicMock()
    manager.probe_openclaw_status.return_value = ("stopped", None)
    manager.stop.return_value = ("completed", None)
    return manager


@pytest.fixture
def token_client(_override_service_ok: None, openclaw_manager: MagicMock) -> Generator[TestClient, None, None]:
    app.dependency_overrides[get_openclaw_manager] = lambda: openclaw_manager
    with TestClient(app, headers=_AUTH_HEADERS) as client:
        yield client
    install_runtime_registry(None)


def test_auth_token_signs_the_agent_in(token_client: TestClient, tmp_path: Path, openclaw_manager: MagicMock) -> None:
    r = token_client.post("/auth/token", json=_SIGN_IN)
    assert r.status_code == 200
    body = r.json()
    connected_at = body.pop("connected_at")
    assert connected_at.endswith("Z")
    assert body == {
        "connected": True,
        "user_id": "35922ddf-4020-5179-b163-3d90bcb86b00",
        "user_email": "u@example.com",
        "user_name": "User",
    }
    assert token_client.get("/auth/status").json() == {**body, "connected_at": connected_at}
    stored = CredentialsStorage(tmp_path).load()
    assert stored is not None
    assert stored.agent_token == "sca_desktop-Token_1"
    # The agent's own `sellerclaw` commands sign in with the same token.
    assert "sca_desktop-Token_1" in (tmp_path / ".config" / "sellerclaw" / "config.toml").read_text()
    openclaw_manager.stop.assert_not_called()


def test_auth_token_needs_the_local_key(token_client: TestClient, tmp_path: Path) -> None:
    del token_client.headers["Authorization"]
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 401
    assert CredentialsStorage(tmp_path).load() is None


@pytest.mark.parametrize(
    ("change", "field"),
    [
        pytest.param({"agent_token": "scc_connector"}, "agent_token", id="not-an-agent-token"),
        pytest.param({"agent_token": "sca_a b\n"}, "agent_token", id="not-a-token"),
        pytest.param({"agent_token": None}, "agent_token", id="no-token"),
        pytest.param({"user_id": "42"}, "user_id", id="user-id-is-not-a-uuid"),
        pytest.param({"user_email": ""}, "user_email", id="no-email"),
        pytest.param({"user_name": None}, "user_name", id="no-name"),
    ],
)
def test_auth_token_refuses_a_malformed_sign_in(
    token_client: TestClient, tmp_path: Path, change: dict[str, Any], field: str
) -> None:
    r = token_client.post("/auth/token", json={**_SIGN_IN, **change})
    assert r.status_code == 422
    assert r.json() == {"detail": {"code": "invalid_sign_in", "message": f"Missing or malformed: {field}."}}
    assert CredentialsStorage(tmp_path).load() is None


def test_auth_token_refusal_never_quotes_the_token(token_client: TestClient) -> None:
    r = token_client.post("/auth/token", json={"agent_token": "sca_secret"})
    assert r.status_code == 422
    assert r.json()["detail"]["message"] == "Missing or malformed: user_email, user_id, user_name."
    assert "sca_secret" not in r.text


# --- another account on the same machine -----------------------------------------------------------

_OTHER = {**_SIGN_IN, "agent_token": "sca_other", "user_id": "99999999-9999-4999-8999-999999999999"}
_INSTANCE = UUID("22222222-2222-4222-8222-222222222222")


@pytest.fixture
def cookies(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A browser sign-in the first account made on this machine."""
    monkeypatch.setenv("OPENCLAW_STATE_DIR", str(tmp_path / "openclaw"))
    path = tmp_path / "openclaw" / "browser" / "openclaw" / "user-data" / "Default" / "Cookies"
    path.parent.mkdir(parents=True)
    path.write_text("the first account's")
    return path


def test_another_account_finds_nothing_of_the_first(
    token_client: TestClient, tmp_path: Path, openclaw_manager: MagicMock, cookies: Path
) -> None:
    """Stopped and emptied with nobody signed in: the ping loop cannot connect in between and tell the
    cloud that OpenClaw runs, which would leave it stopped for the new account."""
    session = EdgeSessionStorage(tmp_path)
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200
    session.save(agent_instance_id=_INSTANCE, protocol_version=1)
    seen: list[tuple[bool, bool, bool]] = []

    def stop() -> tuple[str, None]:
        signed_in = CredentialsStorage(tmp_path).load() is not None
        seen.append((signed_in, session.load() is not None, cookies.exists()))
        return "completed", None

    openclaw_manager.stop.side_effect = stop

    assert token_client.post("/auth/token", json=_OTHER).status_code == 200

    assert seen == [(False, False, True)]
    assert not cookies.exists()
    openclaw_manager.close_browser.assert_called_once()
    stored = CredentialsStorage(tmp_path).load()
    assert stored is not None
    assert (str(stored.user_id), stored.agent_token) == (_OTHER["user_id"], "sca_other")


def test_the_same_account_again_interrupts_nothing(
    token_client: TestClient, tmp_path: Path, openclaw_manager: MagicMock, cookies: Path
) -> None:
    session = EdgeSessionStorage(tmp_path)
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200
    session.save(agent_instance_id=_INSTANCE, protocol_version=1)

    assert token_client.post("/auth/token", json={**_SIGN_IN, "agent_token": "sca_newer"}).status_code == 200

    assert session.load() is not None
    assert cookies.exists()
    openclaw_manager.stop.assert_not_called()


@pytest.mark.parametrize(
    ("then", "kept"),
    [pytest.param(_SIGN_IN, True, id="same-account"), pytest.param(_OTHER, False, id="another-account")],
)
def test_a_sign_out_does_not_forget_whose_state_is_here(
    token_client: TestClient, cookies: Path, then: dict[str, Any], kept: bool
) -> None:
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200
    assert token_client.post("/auth/disconnect").status_code == 200
    assert cookies.exists()

    assert token_client.post("/auth/token", json=then).status_code == 200

    assert cookies.exists() is kept


def test_state_without_an_owner_on_record_is_never_deleted(
    token_client: TestClient, openclaw_manager: MagicMock, cookies: Path
) -> None:
    """Signed out on a version that kept no record: whose it is cannot be known."""
    assert token_client.post("/auth/token", json=_OTHER).status_code == 200

    assert cookies.exists()
    openclaw_manager.stop.assert_not_called()


def test_a_machine_updated_from_a_version_without_a_record_knows_its_owner(
    _override_service_ok: None, tmp_path: Path, openclaw_manager: MagicMock, cookies: Path
) -> None:
    CredentialsStorage(tmp_path).save(
        user_id=UUID(_SIGN_IN["user_id"]),
        user_email="u@example.com",
        user_name="User",
        agent_token="sca_before_the_update",
        connected_at="2026-12-24T00:00:00Z",
    )
    app.dependency_overrides[get_openclaw_manager] = lambda: openclaw_manager
    with TestClient(app, headers=_AUTH_HEADERS) as client:
        assert cookies.exists(), "the start itself deletes nothing"
        assert client.post("/auth/token", json=_OTHER).status_code == 200
    assert not cookies.exists()


@pytest.mark.parametrize("in_the_way", ["openclaw", "files"])
def test_a_machine_that_cannot_be_cleared_takes_no_other_account(
    token_client: TestClient,
    tmp_path: Path,
    openclaw_manager: MagicMock,
    cookies: Path,
    monkeypatch: pytest.MonkeyPatch,
    in_the_way: str,
) -> None:
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200
    with monkeypatch.context() as patch:
        if in_the_way == "openclaw":
            openclaw_manager.stop.return_value = ("failed", "supervisorctl timed out")
        else:
            patch.setattr(account_change, "forget_owner_state", MagicMock(side_effect=OSError("busy")))
        r = token_client.post("/auth/token", json=_OTHER)

    assert r.status_code == 500
    assert r.json()["detail"]["code"] == "previous_account_in_the_way"
    assert CredentialsStorage(tmp_path).load() is None, "two accounts never share one OpenClaw"
    # Tried again once the machine lets go: the first account is still known to be the owner.
    openclaw_manager.stop.return_value = ("completed", None)
    assert token_client.post("/auth/token", json=_OTHER).status_code == 200
    assert not cookies.exists()


def test_another_account_through_the_browser_code(
    token_client: TestClient, tmp_path: Path, openclaw_manager: MagicMock, cookies: Path
) -> None:
    class _Approved(_FakeAuthClientOk):
        async def poll_device_token(self, *, device_code: str) -> DeviceTokenPollResult:
            _ = device_code
            auth = AgentAuthResult(
                agent_token="sca_other", user_id=UUID(_OTHER["user_id"]), user_email="o@example.com", user_name="O"
            )
            return DeviceTokenPollResult(pending=False, error=None, auth=auth)

    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200
    app.dependency_overrides[get_cloud_auth_service] = lambda: CloudAuthService(
        auth_client=_Approved(),
        credentials_storage=CredentialsStorage(tmp_path),
        session_storage=EdgeSessionStorage(tmp_path),
    )

    r = token_client.get("/auth/device/poll", params={"device_code": "dc"})

    assert (r.status_code, r.json()["status"]) == (200, "completed")
    openclaw_manager.stop.assert_called_once()
    assert not cookies.exists()


@pytest.mark.parametrize("openclaw_status", ["running", "stopped"])
def test_a_sign_out_stops_openclaw_and_its_scheduled_jobs(
    token_client: TestClient,
    tmp_path: Path,
    openclaw_manager: MagicMock,
    monkeypatch: pytest.MonkeyPatch,
    openclaw_status: str,
) -> None:
    order: list[str] = []

    async def reconcile() -> bool:
        order.append("standby")
        return True

    def stop() -> tuple[str, None]:
        assert CredentialsStorage(tmp_path).load() is None
        order.append("stop")
        return "completed", None

    standby = get_cron_standby(tmp_path)
    monkeypatch.setattr(standby, "reconcile", reconcile)
    openclaw_manager.probe_openclaw_status.return_value = (openclaw_status, None)
    openclaw_manager.stop.side_effect = stop
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200

    assert token_client.post("/auth/disconnect").status_code == 200

    # The jobs are told while OpenClaw can still hear it: only a running one can.
    assert order == (["standby", "stop"] if openclaw_status == "running" else ["stop"])
    assert standby.is_standby()


def test_a_sign_out_succeeds_even_when_openclaw_does_not_stop(
    token_client: TestClient, tmp_path: Path, openclaw_manager: MagicMock
) -> None:
    openclaw_manager.stop.return_value = ("failed", "supervisorctl timed out")
    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200

    assert token_client.post("/auth/disconnect").status_code == 200

    assert CredentialsStorage(tmp_path).load() is None


def test_auth_token_forgets_what_the_previous_sign_in_left(token_client: TestClient) -> None:
    registry = EdgeRuntimeRegistry()
    registry.mark_ping_error("Your agent runs in the cloud", code="agent_runs_in_cloud")
    install_runtime_registry(registry)

    assert token_client.post("/auth/token", json=_SIGN_IN).status_code == 200

    ping = token_client.get("/health").json()["tasks"]["ping_loop"]
    assert (ping["consecutive_errors"], ping["last_error"], ping["last_error_code"]) == (0, None, None)


@pytest.mark.parametrize(
    ("saved", "stale"),
    [
        pytest.param({"manifest": 100, "sign_in": 200}, True, id="settings-of-an-earlier-sign-in"),
        pytest.param({"manifest": 200, "sign_in": 100}, False, id="settings-of-this-sign-in"),
        pytest.param({"manifest": 100}, False, id="signed-in-by-the-environment"),
        pytest.param({"sign_in": 100}, False, id="no-settings-yet"),
    ],
)
def test_settings_saved_before_this_sign_in_are_told_apart(
    tmp_path: Path, saved: dict[str, int], stale: bool
) -> None:
    """They do not say what the owner has linked while the agent worked elsewhere."""
    paths = {"manifest": ManifestStorage(tmp_path).manifest_path, "sign_in": CredentialsStorage(tmp_path).credentials_path}
    for name, saved_at in saved.items():
        paths[name].write_text("{}", encoding="utf-8")
        os.utime(paths[name], (saved_at, saved_at))

    assert _saved_before_this_sign_in(paths["manifest"], tmp_path) is stale
