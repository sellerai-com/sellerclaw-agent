"""The ChatGPT sign-in of the running OpenClaw, without a terminal.

``openclaw models auth login`` is a terminal front for the same gateway calls: ``models.authLogin``
starts a sign-in and ``wizard.next`` waits for its next step. One of the steps carries the code the
owner enters on OpenAI's page; the sign-in itself stays between the owner, OpenAI and OpenClaw.
"""

from __future__ import annotations

import contextlib
import uuid
from collections.abc import Callable
from typing import Any, Final

from openclaw_diagnostics.gateway import GatewayError

from sellerclaw_agent.cloud.whatsapp_channel import (
    GatewayFactory,
    WhatsappGatewayConnection,
    default_gateway_factory,
)

#: OpenClaw's name for ChatGPT's device-code sign-in (``<provider>/<choice>``), and the agent whose
#: store takes it — the ones ``openclaw models auth login --device-code`` resolves to.
_AUTH_CHOICE: Final = "openai/openai"
_AGENT_ID: Final = "supervisor"

_START_TIMEOUT_S: Final = 60.0
#: OpenClaw ends the whole sign-in itself after 25 minutes.
_STEP_TIMEOUT_S: Final = 1560.0
_CANCEL_TIMEOUT_S: Final = 5.0

#: OpenClaw's failure reasons, said to the owner.
_REASONS: Final = {
    "device_code_expired": "The code expired before it was used.",
    "device_code_denied": "The sign-in was refused on OpenAI's page.",
    "consent_denied": "The sign-in was refused on OpenAI's page.",
    "admin_blocked": "Your organization does not allow this sign-in.",
    "account_unavailable": "OpenAI does not allow this account to be used here.",
    "rate_limited": "OpenAI is limiting sign-ins right now. Try again in a few minutes.",
    "provider_unavailable": "OpenAI is not available right now. Try again in a few minutes.",
    "network": "OpenAI could not be reached.",
    "host_network_blocked": "This computer's network blocked the connection to OpenAI.",
    "timed_out": "The sign-in took too long.",
}
_DID_NOT_FINISH: Final = "The sign-in did not finish."

OnCode = Callable[[str, str], None]


class SignInFailedError(Exception):
    """The sign-in came to nothing; the text is a short reason for the owner."""


def offers_chatgpt_sign_in(auth_status: Any) -> bool:
    """Whether ``models.authStatus`` lists the sign-in: only once ChatGPT's provider has loaded.

    ``openai`` alone says nothing, it is always there for API keys."""
    capabilities = auth_status.get("providerCapabilities") if isinstance(auth_status, dict) else None
    return any(
        option.get("id") == _AUTH_CHOICE
        for provider in capabilities or []
        for option in provider.get("loginOptions") or []
    )


async def sign_in(on_code: OnCode, *, gateway_factory: GatewayFactory = default_gateway_factory) -> None:
    """Sign in to ChatGPT; ``on_code(code, url)`` is called once the owner can go to the page.

    Returns when OpenClaw has saved the sign-in. Cancelling the task takes the code back.
    """
    session_id = str(uuid.uuid4())
    try:
        async with gateway_factory() as gateway:
            try:
                await gateway.call(
                    "models.authLogin",
                    {"sessionId": session_id, "agentId": _AGENT_ID, "authChoice": _AUTH_CHOICE},
                    timeout=_START_TIMEOUT_S,
                )
                outcome = await _follow(gateway, session_id, on_code)
            except BaseException:
                # Left alone, OpenClaw waits for the owner for 25 minutes and counts as busy.
                with contextlib.suppress(GatewayError):
                    await gateway.call(
                        "wizard.cancel", {"sessionId": session_id, "closeInput": True}, timeout=_CANCEL_TIMEOUT_S
                    )
                raise
    except GatewayError as exc:
        raise SignInFailedError("OpenClaw did not carry out the sign-in.") from exc
    if outcome.get("status") != "done":
        raise SignInFailedError(_REASONS.get(str(outcome.get("reason")), _DID_NOT_FINISH))


async def _follow(gateway: WhatsappGatewayConnection, session_id: str, on_code: OnCode) -> dict[str, Any]:
    """Take the steps until the last answer. The step with the code comes again with every update."""
    shown = None
    answer: dict[str, Any] = {}
    while True:
        said = await gateway.call("wizard.next", {"sessionId": session_id, **answer}, timeout=_STEP_TIMEOUT_S)
        if not isinstance(said, dict):
            raise GatewayError("wizard.next answered without a step")
        if said.get("done"):
            return said
        answer = {}
        step = said.get("step") or {}
        device_code = step.get("deviceCode")
        if device_code:
            code, url = device_code.get("code"), step.get("externalUrl")
            if not isinstance(code, str) or not isinstance(url, str) or not url.startswith("https://"):
                raise GatewayError("the device code step has no code or no page")
            if code != shown:
                shown = code
                on_code(code, url)
        elif step.get("type") == "note":
            answer = {"answer": {"stepId": step.get("id")}}
        elif step.get("executor") != "gateway":
            raise SignInFailedError("OpenClaw did not offer a sign-in with a code.")
