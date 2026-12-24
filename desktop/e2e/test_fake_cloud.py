"""The fake cloud asked by the agent's own clients, so it cannot drift away from what the agent
understands. From the repository's root: `uv run --extra server python -m pytest desktop/e2e`.
"""

from __future__ import annotations

import asyncio
import json
from collections.abc import Iterator
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from uuid import UUID, uuid4

import httpx
import pytest
from fake_cloud import USER, Cloud, running

from sellerclaw_agent.cloud.auth_client import AgentAuthResult, SellerClawAuthClient
from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.edge_sse_common import raise_for_edge_sse_status
from sellerclaw_agent.cloud.exceptions import (
    CloudAgentMoveInProgressError,
    CloudAgentRunsInCloudError,
    CloudAuthError,
    CloudConnectionAlreadyActiveError,
    CloudConnectionInactiveError,
    CloudSessionInvalidatedError,
)
from sellerclaw_agent.cloud.sse_codec import iter_sse_events

pytestmark = pytest.mark.unit


@pytest.fixture
def cloud() -> Cloud:
    return Cloud()


@pytest.fixture
def log() -> list[str]:
    return []


@pytest.fixture
def address(cloud: Cloud, log: list[str]) -> Iterator[str]:
    with running(cloud, tell=log.append) as port:
        yield f"http://127.0.0.1:{port}"


async def _sign_in(address: str) -> AgentAuthResult:
    client = SellerClawAuthClient(base_url=address)
    code = await client.request_device_code()
    assert code.verification_uri == f"{address}/auth/device?code={code.user_code}"
    assert (await client.poll_device_token(device_code=code.device_code)).pending
    approved = await client.poll_device_token(device_code=code.device_code)
    assert (await client.poll_device_token(device_code=code.device_code)).error == "invalid_device_code"
    assert approved.auth is not None
    return approved.auth


def _agent(address: str, auth: AgentAuthResult, home: Path) -> SellerClawConnectionClient:
    storage = CredentialsStorage(home)
    storage.save(
        user_id=auth.user_id,
        user_email=auth.user_email,
        user_name=auth.user_name,
        agent_token=auth.agent_token,
        connected_at=datetime.now(UTC).isoformat(),
    )
    return SellerClawConnectionClient(credentials_storage=storage, base_url=address)


async def _connect(client: SellerClawConnectionClient) -> UUID:
    answer = await client.connect(
        agent_version="0", protocol_version=1, runs_on="computer", openclaw_status="stopped"
    )
    return answer.agent_instance_id


async def _ping(client: SellerClawConnectionClient, instance: UUID) -> str | None:
    """The command that came with the answer."""
    pong = await client.ping(
        agent_instance_id=instance,
        agent_version="0",
        protocol_version=1,
        openclaw_status="stopped",
        openclaw_error=None,
        command_result=None,
    )
    return None if pong.pending_command is None else pong.pending_command.command_type


async def _where(address: str, auth: AgentAuthResult) -> dict[str, Any]:
    """What the program asks for by itself: the agent has no use for it."""
    async with httpx.AsyncClient(trust_env=False, base_url=address) as client:
        headers = {"Authorization": f"Bearer {auth.agent_token}"}
        answer = await client.get("/agent/hosting/place", headers=headers)
    assert answer.status_code == 200
    return answer.json()


async def _call_off(address: str, auth: AgentAuthResult) -> None:
    async with httpx.AsyncClient(trust_env=False, base_url=address) as client:
        headers = {"Authorization": f"Bearer {auth.agent_token}"}
        assert (await client.delete("/agent/hosting/move-here", headers=headers)).status_code == 204


async def test_the_agent_moves_in_works_and_leaves(cloud: Cloud, address: str, tmp_path: Path) -> None:
    auth = await _sign_in(address)
    assert (str(auth.user_id), auth.user_email) == (USER["id"], USER["email"])
    client = _agent(address, auth, tmp_path)

    with pytest.raises(CloudAgentRunsInCloudError):
        await _connect(client)
    assert await client.move_here() == "moving"
    with pytest.raises(CloudAgentMoveInProgressError):
        await _connect(client)
    instance = await _connect(client)
    assert await _ping(client, instance) is None
    assert cloud.connected
    assert await client.move_here() == "already_here"

    # Stopped and started again: the old session is over, a new one is opened.
    await client.disconnect(agent_instance_id=instance, revoke_tokens=False)
    assert not cloud.online
    with pytest.raises(CloudSessionInvalidatedError):
        await _ping(client, instance)
    instance = await _connect(client)

    await client.disconnect(agent_instance_id=instance)
    with pytest.raises(CloudAuthError):
        await _connect(client)
    assert cloud.knocks == ["agent_runs_in_cloud", "agent_move_in_progress", "connected", "connected"]
    assert (cloud.goodbyes, cloud.signed_out) == (2, 1)


async def test_the_cloud_machine_says_goodbye_before_the_computer_is_let_in(
    cloud: Cloud, address: str, tmp_path: Path
) -> None:
    cloud.goodbye_s = 60
    auth = await _sign_in(address)
    client = _agent(address, auth, tmp_path)
    assert await _where(address, auth) == {
        "place": "cloud",
        "cloud_machine": "running",
        "online": True,
        "blocked_by": None,
    }
    await client.move_here()
    assert (await _where(address, auth))["place"] == "moving_here"
    with pytest.raises(CloudAgentMoveInProgressError):
        await _connect(client)

    # The first knock hands the agent over; the machine is still busy with its last words.
    leaving = await _where(address, auth)
    assert (leaving["place"], leaving["cloud_machine"], leaving["online"]) == ("computer", None, True)
    with pytest.raises(CloudConnectionAlreadyActiveError):
        await _connect(client)
    assert cloud.knocks[-1] == "agent_connection_already_active"
    cloud.goodbye_s = 0
    assert not (await _where(address, auth))["online"]
    await _connect(client)


async def test_a_move_is_called_off_until_the_first_knock(cloud: Cloud, address: str, tmp_path: Path) -> None:
    auth = await _sign_in(address)
    client = _agent(address, auth, tmp_path)
    await _call_off(address, auth)
    await client.move_here()
    await _call_off(address, auth)
    assert (await _where(address, auth))["place"] == "cloud"
    with pytest.raises(CloudAgentRunsInCloudError):
        await _connect(client)

    await client.move_here()
    with pytest.raises(CloudAgentMoveInProgressError):
        await _connect(client)
    await _call_off(address, auth)
    assert (await _where(address, auth))["place"] == "computer"


async def test_a_busy_cloud_machine_is_not_moved(cloud: Cloud, address: str, tmp_path: Path) -> None:
    auth = await _sign_in(address)
    client = _agent(address, auth, tmp_path)
    cloud.machine = "provisioning"
    async with httpx.AsyncClient(trust_env=False, base_url=address) as program:
        headers = {"Authorization": f"Bearer {auth.agent_token}"}
        refused = await program.post("/agent/hosting/move-here", headers=headers)
    assert (refused.status_code, refused.json()["detail"]["code"]) == (409, "hosting_transition_in_flight")

    # It began to stop after the move was asked for: a knock waits and hands nothing over.
    cloud.machine = "running"
    await client.move_here()
    cloud.machine = "stopping"
    with pytest.raises(CloudAgentMoveInProgressError):
        await _connect(client)
    assert (await _where(address, auth))["place"] == "moving_here"
    cloud.machine = "stopped"
    await _connect(client)


@pytest.mark.parametrize(("place", "machine"), [("not_chosen", "running"), ("cloud", "stopped")])
async def test_with_nothing_running_in_the_cloud_the_move_is_done_at_once(
    cloud: Cloud, address: str, tmp_path: Path, place: str, machine: str
) -> None:
    cloud.place, cloud.machine = place, machine
    client = _agent(address, await _sign_in(address), tmp_path)
    with pytest.raises(CloudAgentRunsInCloudError):
        await _connect(client)
    assert await client.move_here() == "moved"
    await _connect(client)


async def test_the_owner_takes_the_agent_back_to_the_cloud(cloud: Cloud, address: str, tmp_path: Path) -> None:
    cloud.place = "computer"
    client = _agent(address, await _sign_in(address), tmp_path)
    instance = await _connect(client)
    cloud.take_back()
    assert await _ping(client, instance) == "disconnect"
    assert await _ping(client, instance) is None
    await client.disconnect(agent_instance_id=instance, revoke_tokens=False)
    with pytest.raises(CloudAgentRunsInCloudError):
        await _connect(client)


async def test_what_the_agent_asks_on_the_way_has_an_answer(
    cloud: Cloud, address: str, tmp_path: Path
) -> None:
    cloud.place = "computer"
    client = _agent(address, await _sign_in(address), tmp_path)
    assert await client.download_state_backup() is None
    assert await client.download_whatsapp_session() is None
    assert await client.fetch_whatsapp_link() is None
    assert await client.fetch_browser_view_session_id() is None
    assert await client.post_cron_runs([]) is False
    assert await client.upload_state_backup(b"archive") is True
    await client.delete_whatsapp_session()


async def test_the_stream_is_only_for_a_connected_agent(cloud: Cloud, address: str, tmp_path: Path) -> None:
    cloud.place = "computer"
    auth = await _sign_in(address)
    instance = await _connect(_agent(address, auth, tmp_path))
    headers = {"Authorization": f"Bearer {auth.agent_token}"}

    async def first_event(instance: UUID) -> str:
        async with (
            httpx.AsyncClient(trust_env=False) as client,
            client.stream(
                "GET", f"{address}/agent/stream", headers=headers, params={"agent_instance_id": str(instance)}
            ) as response,
        ):
            await raise_for_edge_sse_status(response, label="edge_sse")
            async for name, _ in iter_sse_events(response):
                return name
        return ""

    assert await asyncio.wait_for(first_event(instance), 5) == "heartbeat"
    with pytest.raises(CloudConnectionInactiveError):
        await first_event(uuid4())


async def test_a_report_is_kept_and_nothing_secret_is_logged(
    cloud: Cloud, address: str, log: list[str]
) -> None:
    auth = await _sign_in(address)
    async with httpx.AsyncClient(trust_env=False, base_url=address) as client:
        url = "/agent/support-requests/desktop-report"
        assert (await client.post(url, json={})).status_code == 401
        headers = {"Authorization": f"Bearer {auth.agent_token}"}
        assert (await client.post(url, json={"step": "start"}, headers=headers)).status_code == 201
        assert (await client.post(url, content=b"{", headers=headers)).status_code == 422
    assert cloud.reports == [{"step": "start"}]
    assert "sca_" not in json.dumps(log)
    assert log[:2] == ["POST /agent/auth/device/code 200", "POST /agent/auth/device/token 200 authorization_pending"]
