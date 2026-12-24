"""ChatGPT's device-code sign-in over OpenClaw's gateway.

The steps are the ones OpenClaw 2026.12.17 sent for a real start, with another code.
"""

from __future__ import annotations

import asyncio
from types import TracebackType
from typing import Any, Self

import pytest
from openclaw_diagnostics.gateway import GatewayError, GatewayUnreachableError

from sellerclaw_agent.subscription.chatgpt_device_login import SignInFailedError, offers_chatgpt_sign_in, sign_in

pytestmark = pytest.mark.unit

_URL = "https://auth.openai.com/codex/device"


def _progress(message: str, **extra: Any) -> dict[str, Any]:
    step = {"id": message, "type": "progress", "message": message, "executor": "gateway", **extra}
    return {"done": False, "status": "running", "step": step}


def _code(code: str = "GR7K-Q2MXA", **extra: Any) -> dict[str, Any]:
    return _progress(
        f"Enter this one-time code.\n{_URL}\nCode: {code}",
        title="OpenAI Codex device code",
        deviceCode={"code": code, "expiresInMinutes": 15, "message": "Enter this one-time code."},
        **{"externalUrl": _URL, **extra},
    )


_STARTING = [_progress("Starting device code flow…"), _progress("Requesting device code…")]
_DONE = {"done": True, "status": "done"}


class _Gateway:
    """Answers ``wizard.next`` from ``steps``; the end of the list is a sign-in that waits forever."""

    def __init__(self, *steps: Any, refuses: GatewayError | None = None) -> None:
        self.steps = list(steps)
        self.refuses = refuses
        self.calls: list[tuple[str, dict[str, Any]]] = []

    async def __aenter__(self) -> Self:
        if isinstance(self.refuses, GatewayUnreachableError):
            raise self.refuses
        return self

    async def __aexit__(
        self, exc_type: type[BaseException] | None, exc: BaseException | None, tb: TracebackType | None
    ) -> None:
        return None

    async def call(self, method: str, params: dict[str, Any] | None = None, *, timeout: float | None = None) -> Any:
        self.calls.append((method, params or {}))
        if method == "models.authLogin" and self.refuses is not None:
            raise self.refuses
        if method != "wizard.next":
            return {"done": False, "status": "running"}
        if not self.steps:
            await asyncio.Event().wait()
        step = self.steps.pop(0)
        if isinstance(step, BaseException):
            raise step
        return step

    @property
    def methods(self) -> list[str]:
        return [method for method, _params in self.calls]


async def _sign_in(gateway: _Gateway) -> list[tuple[str, str]]:
    codes: list[tuple[str, str]] = []
    await sign_in(lambda code, url: codes.append((code, url)), gateway_factory=lambda: gateway)
    return codes


async def test_the_code_is_told_once_and_the_sign_in_finishes() -> None:
    gateway = _Gateway(*_STARTING, _code(), _code(), _progress("Signed in. Finishing setup…"), _DONE)

    assert await _sign_in(gateway) == [("GR7K-Q2MXA", _URL)]

    method, start = gateway.calls[0]
    assert method == "models.authLogin"
    assert (start["agentId"], start["authChoice"]) == ("supervisor", "openai/openai")
    assert {params["sessionId"] for _method, params in gateway.calls} == {start["sessionId"]}
    assert "wizard.cancel" not in gateway.methods


async def test_a_note_is_passed_by() -> None:
    note = {"done": False, "status": "running", "step": {"id": "n1", "type": "note", "executor": "client"}}
    gateway = _Gateway(note, _code(), _DONE)
    assert len(await _sign_in(gateway)) == 1
    assert gateway.calls[2][1]["answer"] == {"stepId": "n1"}
    assert "answer" not in gateway.calls[3][1]


@pytest.mark.parametrize(
    ("end", "reason"),
    [
        ({"status": "error", "reason": "device_code_expired", "error": "x"}, "The code expired before it was used."),
        ({"status": "error", "reason": "device_code_denied", "error": "x"}, "The sign-in was refused on OpenAI's page."),
        ({"status": "error", "error": "something with details"}, "The sign-in did not finish."),
        ({"status": "cancelled", "error": "cancelled"}, "The sign-in did not finish."),
    ],
)
async def test_a_sign_in_that_ended_without_an_account_says_why(end: dict[str, Any], reason: str) -> None:
    with pytest.raises(SignInFailedError) as failed:
        await _sign_in(_Gateway(_code(), {"done": True, **end}))
    assert str(failed.value) == reason


@pytest.mark.parametrize(
    "gateway",
    [
        pytest.param(_Gateway(refuses=GatewayError("INVALID_REQUEST: no longer available")), id="refused"),
        pytest.param(_Gateway(refuses=GatewayUnreachableError("gateway unreachable")), id="down"),
        pytest.param(_Gateway(*_STARTING, GatewayError("gateway closed")), id="stopped-meanwhile"),
        pytest.param(_Gateway(_code(externalUrl=None)), id="no-page"),
        pytest.param(_Gateway(_code(externalUrl="http://auth.openai.com/codex/device")), id="unsafe-page"),
        pytest.param(
            _Gateway({"done": False, "step": {"id": "t", "type": "text", "executor": "client"}}), id="wants-typing"
        ),
    ],
)
async def test_a_sign_in_openclaw_cannot_carry_out_fails(gateway: _Gateway) -> None:
    with pytest.raises(SignInFailedError):
        await _sign_in(gateway)


async def test_a_cancelled_sign_in_is_taken_back_at_openclaw() -> None:
    gateway = _Gateway(*_STARTING, _code())
    task = asyncio.create_task(_sign_in(gateway))
    while gateway.steps:
        await asyncio.sleep(0)
    task.cancel()
    with pytest.raises(asyncio.CancelledError):
        await task
    method, params = gateway.calls[-1]
    assert (method, params["closeInput"]) == ("wizard.cancel", True)
    assert params["sessionId"] == gateway.calls[0][1]["sessionId"]


def test_the_sign_in_is_offered_only_with_its_provider_loaded() -> None:
    """``openai`` is listed for API keys all the time; the sign-in only once the provider is there."""
    api_key_only = {"providerCapabilities": [{"provider": "openai", "apiKeySupported": True}]}
    google = {"provider": "google", "loginOptions": [{"id": "google/google-ai-ultra", "kind": "oauth"}]}
    openai = {"provider": "openai", "loginOptions": [{"id": "openai/openai", "kind": "device-code"}]}
    assert not offers_chatgpt_sign_in(api_key_only)
    assert not offers_chatgpt_sign_in({"providerCapabilities": [google]})
    assert not offers_chatgpt_sign_in(None)
    assert offers_chatgpt_sign_in({"providerCapabilities": [google, openai]})
