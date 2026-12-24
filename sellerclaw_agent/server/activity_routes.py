"""``/activity``: may this container be replaced now, and hold the agent still while it is.

For the SellerClaw desktop program, which updates the agent by itself. Recreating the container
ends whatever OpenClaw is doing, so the program asks first, then pauses: the sign-ins that live
only in the container are saved and OpenClaw refuses new work for two minutes.
"""

from __future__ import annotations

import asyncio
import contextlib
from collections.abc import Awaitable, Callable
from dataclasses import asdict
from datetime import UTC, datetime, timedelta
from typing import Annotated, Final

import structlog
from fastapi import APIRouter, Depends, HTTPException
from openclaw_diagnostics.gateway import GatewayError, GatewayUnreachableError

from sellerclaw_agent.cloud import active_work
from sellerclaw_agent.cloud.active_work import ActiveWork, Busy, Held, WorkReason
from sellerclaw_agent.cloud.agent_activity import AgentActivityProbe, AgentActivityReader
from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.sign_in_backup import back_up_sign_ins
from sellerclaw_agent.cloud.supervisor_manager import SupervisorContainerManager, create_supervisor_manager
from sellerclaw_agent.server.deps import require_local_api_key
from sellerclaw_agent.server.runtime_registry import get_runtime_registry
from sellerclaw_agent.server.schemas import (
    ActivityReason,
    ActivityResponse,
    PauseBusy,
    PauseReady,
    PauseStopped,
    PauseUnknown,
    ResumeRequest,
    ResumeResponse,
    RunningSession,
)
from sellerclaw_agent.subscription import chatgpt_auth
from sellerclaw_agent.subscription.state import load_choice

_log = structlog.get_logger(__name__)

#: A scheduled task this close to its start is not worth interrupting (the cloud's own updates keep
#: the same distance).
SCHEDULED_RUN_GUARD: Final = timedelta(minutes=10)
SIGN_IN_BACKUP_TIMEOUT_S: Final = 40.0
RETRY_AFTER_S: Final = 20
_COMMAND: Final = ActivityReason(kind="command", count=1)

router = APIRouter(prefix="/activity", dependencies=[Depends(require_local_api_key)])


class OpenClawWork:
    """The gateway side of the routes, one object so tests can stand in for it."""

    async def sessions(self) -> AgentActivityProbe:
        return await AgentActivityReader().probe()

    async def read(self) -> ActiveWork:
        return await active_work.read_active_work()

    async def hold(self) -> Held | Busy:
        return await active_work.hold()

    async def release(self, suspension_id: str) -> None:
        await active_work.release(suspension_id)


def _work() -> OpenClawWork:
    return OpenClawWork()


def _manager() -> SupervisorContainerManager:
    return create_supervisor_manager()


def _keep_sign_ins() -> Callable[[], Awaitable[None]]:
    from sellerclaw_agent.server.app import _get_data_dir

    data_dir = _get_data_dir()

    async def keep() -> None:
        choice = load_choice(data_dir)
        if choice is not None and choice.provider == "chatgpt":
            # OpenClaw may have renewed the ChatGPT sign-in since the last minute's copy.
            await asyncio.to_thread(chatgpt_auth.snapshot, data_dir, chatgpt_auth.openclaw_state_dir())
        client = SellerClawConnectionClient(credentials_storage=CredentialsStorage(data_dir))
        await back_up_sign_ins(client)

    return keep


@router.get("")
async def get_activity(
    work: Annotated[OpenClawWork, Depends(_work)],
    manager: Annotated[SupervisorContainerManager, Depends(_manager)],
) -> ActivityResponse:
    status, status_error = await asyncio.to_thread(manager.probe_openclaw_status)
    if _command_running():
        # Also with OpenClaw down: a start is on its way, or a stop is still saving the sign-ins.
        return ActivityResponse(state="busy", safe_to_update=False, reasons=[_COMMAND])
    if status == "stopped":
        return _stopped(None)
    if status == "starting":
        return ActivityResponse(state="starting", safe_to_update=False)
    try:
        active = await work.read()
        sessions = await work.sessions()
        if sessions.running_sessions is None:
            raise GatewayError(sessions.error or "OpenClaw did not say which chats are running")
    except GatewayError as exc:
        # The supervisor is not sure about OpenClaw and nothing answers in its place: it is down.
        if status == "error" and isinstance(exc, GatewayUnreachableError):
            return _stopped(status_error)
        return ActivityResponse(state="unknown", safe_to_update=False, error=str(exc)[:300])
    reasons = _to_reasons(active.reasons)
    if not reasons and sessions.running_sessions:
        reasons = [ActivityReason(kind="session-run", count=len(sessions.running_sessions))]
    due = active.next_scheduled_run_at
    due_soon = due is not None and abs(due - datetime.now(UTC)) <= SCHEDULED_RUN_GUARD
    return ActivityResponse(
        state="busy" if reasons else "idle",
        safe_to_update=not reasons and not due_soon,
        reasons=reasons,
        running=[RunningSession.model_validate(row) for row in sessions.running_sessions],
        idle_seconds=sessions.idle_seconds,
        next_scheduled_run_at=due,
    )


@router.post("/pause")
async def pause(
    work: Annotated[OpenClawWork, Depends(_work)],
    manager: Annotated[SupervisorContainerManager, Depends(_manager)],
    keep_sign_ins: Annotated[Callable[[], Awaitable[None]], Depends(_keep_sign_ins)],
) -> PauseReady | PauseBusy | PauseStopped | PauseUnknown:
    """Save the sign-ins and hold OpenClaw still, if nothing is running; called again it renews the hold."""
    status, _status_error = await asyncio.to_thread(manager.probe_openclaw_status)
    if _command_running():
        return PauseBusy(reasons=[_COMMAND], retry_after_seconds=RETRY_AFTER_S)
    if status == "stopped":
        return PauseStopped()
    # "starting" is asked too: that is how an OpenClaw we hold looks from outside.
    try:
        # The sign-ins go first: an upload can take a while, and a message the owner sends to a held
        # OpenClaw is refused. One we hold already does not answer the question, and has them saved.
        with contextlib.suppress(GatewayError):
            active = await work.read()
            if active.reasons:
                return PauseBusy(reasons=_to_reasons(active.reasons), retry_after_seconds=RETRY_AFTER_S)
            await _in_time(keep_sign_ins)
        held = await work.hold()
    except GatewayError as exc:
        if status == "error" and isinstance(exc, GatewayUnreachableError):
            return PauseStopped()
        return PauseUnknown(error=str(exc)[:300])
    if isinstance(held, Busy):
        return PauseBusy(reasons=_to_reasons(held.reasons), retry_after_seconds=RETRY_AFTER_S)
    return PauseReady(suspension_id=held.suspension_id, expires_at=held.expires_at)


@router.post("/resume")
async def resume(body: ResumeRequest, work: Annotated[OpenClawWork, Depends(_work)]) -> ResumeResponse:
    """The update did not happen: let OpenClaw work again now instead of in two minutes."""
    try:
        await work.release(body.suspension_id)
    except GatewayError as exc:
        raise HTTPException(
            status_code=502, detail={"code": "gateway_error", "message": str(exc)[:300]}
        ) from exc
    return ResumeResponse()


def _command_running() -> bool:
    registry = get_runtime_registry()
    return registry is not None and registry.snapshot_tasks()["command_executor"]["current_command_id"] is not None


def _stopped(error: str | None) -> ActivityResponse:
    return ActivityResponse(state="stopped", safe_to_update=True, running=[], error=error)


def _to_reasons(reasons: tuple[WorkReason, ...]) -> list[ActivityReason]:
    return [ActivityReason(**asdict(reason)) for reason in reasons]


async def _in_time(keep_sign_ins: Callable[[], Awaitable[None]]) -> None:
    """Best effort: the last periodic copy still exists when this one fails."""
    try:
        async with asyncio.timeout(SIGN_IN_BACKUP_TIMEOUT_S):
            await keep_sign_ins()
    except Exception as exc:  # noqa: BLE001
        _log.warning("pause_sign_in_backup_failed", error=str(exc)[:300] or type(exc).__name__)
