"""Signing out, and signing in as somebody else, while OpenClaw works on this machine."""

from __future__ import annotations

import asyncio
import sqlite3
from collections.abc import Callable
from concurrent.futures import Executor
from pathlib import Path
from typing import TypeVar

import structlog

from sellerclaw_agent.cloud.auth_client import AgentAuthResult
from sellerclaw_agent.cloud.browser_tunnel import get_browser_tunnel_manager
from sellerclaw_agent.cloud.cron_standby import get_cron_standby
from sellerclaw_agent.cloud.restore_after_connect import get_post_connect_restore
from sellerclaw_agent.cloud.service import AuthStatus, CloudAuthService
from sellerclaw_agent.cloud.state_backup import default_openclaw_state_dir
from sellerclaw_agent.cloud.state_owner import StateOwner, forget_owner_state
from sellerclaw_agent.cloud.supervisor_manager import SupervisorContainerManager
from sellerclaw_agent.subscription.monitor import get_ai_subscription_monitor

_log = structlog.get_logger(__name__)

_T = TypeVar("_T")

#: One change at a time: each clears the sign-in, stops OpenClaw and only then goes on.
_changing = asyncio.Lock()


class PreviousAccountInTheWayError(RuntimeError):
    """The previous account's OpenClaw or files could not be cleared away; nobody is signed in now."""


async def sign_out(
    *,
    service: CloudAuthService,
    manager: SupervisorContainerManager,
    data_dir: Path,
    supervisor: Executor | None,
) -> None:
    """OpenClaw stops too, as when the cloud revokes the token: signed out, it would go on answering
    the owner's messengers and running their jobs, and the next sign-in would find it at work."""
    async with _changing:
        await service.disconnect()
        standby = get_cron_standby(data_dir)
        standby.request_standby()
        status, _error = await _on_supervisor(supervisor, manager.probe_openclaw_status)
        if status == "running":
            await standby.reconcile()
        outcome, error = await _on_supervisor(supervisor, manager.stop)
        if outcome != "completed":
            _log.warning("sign_out_openclaw_stop_failed", outcome=outcome, error=(error or "")[:300])


async def sign_in(
    result: AgentAuthResult,
    *,
    service: CloudAuthService,
    manager: SupervisorContainerManager,
    data_dir: Path,
    supervisor: Executor | None,
) -> AuthStatus:
    """Keep the sign-in; what a different account left on this machine goes first."""
    owner = StateOwner(data_dir)
    async with _changing:
        previous = service.get_status().user_id or owner.load()
        if previous is not None and previous != result.user_id:
            await _clear_previous_account(
                service=service, manager=manager, data_dir=data_dir, supervisor=supervisor
            )
        owner.remember(result.user_id)
        return service.accept_sign_in(result)


async def _clear_previous_account(
    *,
    service: CloudAuthService,
    manager: SupervisorContainerManager,
    data_dir: Path,
    supervisor: Executor | None,
) -> None:
    """OpenClaw works for the previous account, with its token and stores, and what is on disk is
    that account's. All of it goes while nobody is signed in, so the ping loop cannot connect in
    between: the next connect finds OpenClaw stopped, and the cloud starts it for the new account."""
    service.forget_sign_in()
    restore = get_post_connect_restore()
    if restore is not None:
        await asyncio.to_thread(restore.abandon)
    get_browser_tunnel_manager().stop()
    outcome, error = await _on_supervisor(supervisor, manager.stop)
    if outcome != "completed":
        _log.error("previous_account_openclaw_stop_failed", outcome=outcome, error=(error or "")[:300])
        raise PreviousAccountInTheWayError
    await _on_supervisor(supervisor, manager.close_browser)
    try:
        await asyncio.to_thread(
            forget_owner_state, data_dir=data_dir, state_dir=default_openclaw_state_dir()
        )
    except (OSError, sqlite3.Error) as exc:
        _log.error("previous_account_state_not_removed", error=str(exc)[:300])
        raise PreviousAccountInTheWayError from exc
    monitor = get_ai_subscription_monitor()
    if monitor is not None:
        monitor.refresh_soon()
    _log.warning("previous_account_state_removed")


async def _on_supervisor(supervisor: Executor | None, call: Callable[[], _T]) -> _T:
    """In the queue the cloud's commands run on: a START under way is over before this begins."""
    return await asyncio.get_running_loop().run_in_executor(supervisor, call)
