from __future__ import annotations

import asyncio
import os
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path
from typing import Any
from uuid import UUID

import structlog

from sellerclaw_agent import __version__
from sellerclaw_agent.async_backoff import (
    ping_interval_after_error,
    ping_interval_success,
    ping_interval_when_suspended,
    sleep_until,
)
from sellerclaw_agent.cloud.agent_activity import (
    AgentActivityReader,
    agent_activity_ping_payload,
    create_agent_activity_reader,
)
from sellerclaw_agent.cloud.agent_bearer import resolve_agent_bearer_token
from sellerclaw_agent.cloud.connection_client import (
    SellerClawConnectionClient,
    detect_runs_on,
    openclaw_status_for_connect,
)
from sellerclaw_agent.cloud.connection_state import EdgeSessionStorage
from sellerclaw_agent.cloud.cron_standby import CronStandby, get_cron_standby
from sellerclaw_agent.cloud.restore_after_connect import PostConnectRestore, get_post_connect_restore
from sellerclaw_agent.cloud.sign_in_backup import back_up_browser_sign_ins
from sellerclaw_agent.cloud.state_backup import read_applied_config_version
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.settings import get_openclaw_version
from sellerclaw_agent.cloud.whatsapp_channel import get_whatsapp_status_monitor
from sellerclaw_agent.cloud.exceptions import (
    CloudAgentMoveInProgressError,
    CloudAgentSuspendedError,
    CloudAuthError,
    CloudConnectionAlreadyActiveError,
    CloudConnectionError,
    CloudSessionInvalidatedError,
)
from sellerclaw_agent.cloud.supervisor_manager import (
    BrowserStatusProbe,
    SupervisorContainerManager,
    create_supervisor_manager,
)
from sellerclaw_agent.server.edge_commands import (
    CommandResultStore,
    CompletedRemoteCommand,
    RemoteCommandWork,
)
from sellerclaw_agent.server.event_feed import get_event_feed
from sellerclaw_agent.server.runtime_registry import EdgeRuntimeRegistry
from sellerclaw_agent.subscription.monitor import get_ai_subscription_monitor

_log = structlog.get_logger(__name__)

# v3: understands the browser_stream command and the browser-view tunnel dial-back.
# v4: understands a hook envelope — a named ``/hooks/agent`` hook it forwards and then reports
#     back on, so the cloud learns when the gateway refused a run it could not admit in time.
# v5: understands the whatsapp_link / whatsapp_logout commands and reports the WhatsApp
#     channel state in the ping.
# v6: understands a ``send`` hook envelope — a ready text the gateway sends to a messenger as
#     written (no agent turn), so the cloud's notifications can reach WhatsApp at all.
# v7: OpenClaw's native cron is the only scheduler: the agent reports its cron store
#     (``/agent/cron/state`` + ``/agent/cron/runs``), restores the jobs the cloud hands back, and
#     executes ``cron_command`` frames. The ``scheduled_run`` / ``feasibility_check`` frames and
#     the ``/agent/cron/snapshot`` report are gone.
# v8: understands a ``steer`` hook envelope — text handed to a session's active run (OpenClaw
#     ``steerActiveRun``), reported back like any named hook — and ``session_question`` frames: a
#     read-only side question to a session (``forkSession``), answered to
#     ``/agent/session-questions/{request_id}``.
# v9: may run on the owner's own ChatGPT / Claude subscription and reports it in every ping
#     (``ai_subscription``: provider, connected / limit reached / signed out, usage windows).
# v10: says on ``connect`` where it runs (``runs_on``: cloud machine / the owner's computer) and
#     whether OpenClaw is already up (``openclaw_status``); waits instead of competing when the
#     owner's agent runs elsewhere (409 ``agent_runs_in_cloud`` / ``agent_runs_on_computer`` /
#     ``agent_move_in_progress``); understands the ``ai_subscription_disconnect`` command (back to
#     credits from the web panel); stops OpenClaw when its token is revoked.
#
# Every ping carries this constant, not the version saved with the edge session at connect:
# with a persistent /data (self-hosted, local compose) a session saved by an older agent
# survives the upgrade, and the cloud would keep gating new commands on the old number.
AGENT_PROTOCOL_VERSION = 10

#: Seconds between knocks while the cloud says a move to this computer is under way
#: (``agent_move_in_progress``): the cloud machine is saying goodbye and lets go within seconds.
HAND_OVER_RETRY_S = 5.0

# Underlying OpenClaw runtime version, baked into the image from the OpenClaw tag at
# build time (runtime/Dockerfile -> ENV OPENCLAW_VERSION). Reported to the cloud so the
# agent-info UI can show which OpenClaw build is running. None on images without it.
OPENCLAW_VERSION = get_openclaw_version()


def _ai_subscription_payload() -> dict[str, Any] | None:
    """What the owner's own subscription monitor last saw, or ``None`` (credits / not running)."""
    monitor = get_ai_subscription_monitor()
    return monitor.latest_payload() if monitor is not None else None


def _browser_ping_payload(probe: BrowserStatusProbe) -> dict[str, object]:
    pages = [{"url": p.url, "title": p.title, "type": p.page_type} for p in (probe.pages or ())]
    return {
        "status": probe.status,
        "kasmvnc_running": probe.kasmvnc_running,
        "chrome_running": probe.chrome_running,
        "error": probe.error,
        "pages": pages,
    }


_PERIODIC_STATE_BACKUP_SECONDS = 4 * 3600


async def _reconcile_cron_standby(standby: CronStandby, openclaw_status: str) -> None:
    """Deliver the cron standby wish to the plugin; only a running OpenClaw can take it."""
    if openclaw_status != "running":
        return
    try:
        await standby.reconcile()
    except Exception as exc:  # noqa: BLE001 - the ping loop must outlive any plugin trouble
        _log.warning("cron_standby_reconcile_failed", error=str(exc)[:300])


async def _stop_openclaw_token_revoked(
    *,
    loop: asyncio.AbstractEventLoop,
    supervisor_executor: ThreadPoolExecutor,
    container_mgr: SupervisorContainerManager,
    openclaw_status: str,
) -> None:
    """The cloud revoked this agent's token: the owner's agent runs somewhere else now (moved to
    another machine, replaced on a redeploy, signed out). OpenClaw stops here, so its Telegram and
    WhatsApp never answer the owner from two machines at once."""
    if openclaw_status == "stopped":
        return
    outcome, err = await loop.run_in_executor(supervisor_executor, container_mgr.stop)
    if outcome == "completed":
        _log.warning("edge_token_revoked_openclaw_stopped")
    else:
        _log.warning("edge_token_revoked_openclaw_stop_failed", outcome=outcome, error=(err or "")[:300])


async def _wait_for_a_new_sign_in(stop: asyncio.Event, creds_storage: CredentialsStorage) -> None:
    """The owner moved the agent away and the goodbye retired this token: stay quiet until someone
    signs in here anew. A cloud machine's token never changes, so it is quiet until it is destroyed."""
    retired = resolve_agent_bearer_token(creds_storage)
    while not stop.is_set() and resolve_agent_bearer_token(creds_storage) == retired:
        await sleep_until(stop, ping_interval_success())


async def run_edge_ping_loop(
    stop: asyncio.Event,
    *,
    command_queue: asyncio.Queue[RemoteCommandWork],
    result_store: CommandResultStore,
    supervisor_executor: ThreadPoolExecutor,
    registry: EdgeRuntimeRegistry,
    cron_standby: CronStandby | None = None,
    post_connect_restore: PostConnectRestore | None = None,
) -> None:
    """Background task: maintain SellerClaw edge session; commands run in executor task."""
    data_dir = Path(os.environ.get("SELLERCLAW_DATA_DIR", "/data"))
    standby = cron_standby or get_cron_standby(data_dir)
    # Installed by the app lifespan; absent (no restore) when the loop runs on its own, as in tests.
    restore = post_connect_restore or get_post_connect_restore()
    runs_on = detect_runs_on()
    creds_storage = CredentialsStorage(data_dir)
    session_storage = EdgeSessionStorage(data_dir)
    client = SellerClawConnectionClient(credentials_storage=creds_storage)
    container_mgr = create_supervisor_manager()
    feed = get_event_feed()
    activity_reader = create_agent_activity_reader(feed.saw_sessions)
    loop = asyncio.get_running_loop()
    openclaw_status = os.environ.get("SELLERCLAW_REPORTED_OPENCLAW_STATUS", "stopped")
    openclaw_error = os.environ.get("SELLERCLAW_REPORTED_OPENCLAW_ERROR") or None

    consecutive_errors = 0
    dispatched_command_id: UUID | None = registry.get_last_dispatched_command_id()
    last_backup_at = time.monotonic()
    # A session found at the start of this process belongs to the process before it.
    session_is_ours = False

    while not stop.is_set():
        sleep_seconds = ping_interval_success()
        bearer = resolve_agent_bearer_token(creds_storage)
        if bearer is None:
            await sleep_until(stop, sleep_seconds)
            continue

        pending_ack = await result_store.get_pending_ack()
        if pending_ack is not None:
            sess_for_ack = session_storage.load()
            if (
                sess_for_ack is None
                or sess_for_ack.agent_instance_id != pending_ack.work.instance_id
            ):
                _log.info(
                    "edge_command_ack_dropped_session_lost",
                    command_id=str(pending_ack.work.command_id),
                    command_type=pending_ack.work.command_type,
                )
                await result_store.clear_pending_ack()
                dispatched_command_id = None
                registry.set_last_dispatched_command_id(None)
                continue

            ok = await _flush_command_ack(
                pending_ack=pending_ack,
                client=client,
                creds_storage=creds_storage,
                session_storage=session_storage,
                result_store=result_store,
                container_mgr=container_mgr,
                activity_reader=activity_reader,
                loop=loop,
                supervisor_executor=supervisor_executor,
                registry=registry,
            )
            if ok:
                consecutive_errors = 0
                registry.mark_ping_success()
                dispatched_command_id = None
                registry.set_last_dispatched_command_id(None)
                await result_store.clear_pending_ack()
                cmd_type = pending_ack.work.command_type
                instance_id = pending_ack.work.instance_id
                if cmd_type == "disconnect":
                    try:
                        await client.disconnect(agent_instance_id=instance_id)
                    except (CloudAuthError, CloudConnectionError) as exc:
                        _log.warning("edge_disconnect_notify_failed", error=str(exc))
                    session_storage.clear()
                    await _wait_for_a_new_sign_in(stop, creds_storage)
            else:
                consecutive_errors += 1
                sleep_seconds = ping_interval_after_error(consecutive_errors)
                await sleep_until(stop, sleep_seconds)
            continue

        openclaw_status, openclaw_error = await loop.run_in_executor(
            supervisor_executor,
            container_mgr.probe_openclaw_status,
        )
        browser_probe = await loop.run_in_executor(
            supervisor_executor,
            container_mgr.probe_browser_status,
        )
        browser_payload = _browser_ping_payload(browser_probe)
        feed.saw_openclaw(openclaw_status)
        activity_payload = agent_activity_ping_payload(await activity_reader.probe())

        sess = session_storage.load()
        instance_id: UUID
        try:
            if sess is not None and not session_is_ours and openclaw_status == "stopped":
                # Killed without a goodbye (a power cut, a crash of the computer). The cloud still
                # takes pings for that session, but it starts OpenClaw only on a connect: going on
                # with the old one would leave the agent online and idle for good. Said goodbye to,
                # it does not hold the new connect up either.
                _log.info("edge_session_of_a_killed_process_closed")
                await client.disconnect(agent_instance_id=sess.agent_instance_id, revoke_tokens=False)
                session_storage.clear()
                sess = None
            session_is_ours = True
            if sess is None:
                conn = await client.connect(
                    agent_version=__version__,
                    protocol_version=AGENT_PROTOCOL_VERSION,
                    runs_on=runs_on,
                    openclaw_status=openclaw_status_for_connect(openclaw_status),
                )
                session_storage.save(
                    agent_instance_id=conn.agent_instance_id,
                    protocol_version=AGENT_PROTOCOL_VERSION,
                )
                sess = session_storage.load()
                # A fresh install signs in after the container started, so the entrypoint had no
                # token to restore with: browser sign-ins and WhatsApp come back now, before START.
                if restore is not None:
                    restore.maybe_start(
                        token=resolve_agent_bearer_token(creds_storage),
                        openclaw_status=openclaw_status,
                    )
            if sess is None:
                consecutive_errors += 1
                sleep_seconds = ping_interval_after_error(consecutive_errors)
                await sleep_until(stop, sleep_seconds)
                continue

            instance_id = sess.agent_instance_id
            ping = await client.ping(
                agent_instance_id=instance_id,
                agent_version=__version__,
                protocol_version=AGENT_PROTOCOL_VERSION,
                openclaw_status=openclaw_status,
                openclaw_error=openclaw_error,
                command_result=None,
                browser=browser_payload,
                agent_activity=activity_payload,
                config_version=read_applied_config_version(),
                openclaw_version=OPENCLAW_VERSION,
                whatsapp=get_whatsapp_status_monitor().latest_payload(),
                ai_subscription=_ai_subscription_payload(),
            )
        except CloudConnectionAlreadyActiveError as exc:
            # Another instance holds the owner's session: this one was replaced, is a second copy,
            # or waits for a cloud machine to hand over (protocol 10 names which in ``exc.code``).
            # Its cron jobs must stop before both machines run the same task.
            _log.warning("edge_connect_refused_another_instance_active", code=exc.code, error=str(exc))
            standby.request_standby()
            await _reconcile_cron_standby(standby, openclaw_status)
            registry.mark_ping_error(str(exc), code=exc.code)
            if isinstance(exc, CloudAgentMoveInProgressError):
                # The cloud machine hands over within seconds of its DISCONNECT: knock again soon,
                # not after the 30 s backoff — and a network error after this backs off from scratch.
                consecutive_errors = 0
                await sleep_until(stop, HAND_OVER_RETRY_S)
                continue
            consecutive_errors += 1
            await sleep_until(stop, ping_interval_after_error(consecutive_errors))
            continue
        except CloudAgentSuspendedError:
            _log.warning("edge_agent_suspended_waiting_resume")
            await sleep_until(stop, ping_interval_when_suspended())
            continue
        except CloudSessionInvalidatedError as exc:
            _log.warning("edge_session_invalidated_clearing_session", error=str(exc))
            session_storage.clear()
            registry.mark_ping_error(str(exc))
            await sleep_until(stop, 2.0)
            continue
        except CloudAuthError as exc:
            if resolve_agent_bearer_token(creds_storage) != bearer:
                # The refused token is not the one signed in now.
                continue
            if getattr(exc, "status_code", None) == 401:
                session_storage.clear()
                creds_storage.clear()
                # A revoked token (this machine was replaced on a redeploy, the agent moved to
                # another machine): its cron jobs stop here, before they run beside the new
                # machine's until this one is destroyed — and so does OpenClaw itself.
                standby.request_standby()
                await _reconcile_cron_standby(standby, openclaw_status)
                await _stop_openclaw_token_revoked(
                    loop=loop,
                    supervisor_executor=supervisor_executor,
                    container_mgr=container_mgr,
                    openclaw_status=openclaw_status,
                )
                if resolve_agent_bearer_token(creds_storage) is not None:
                    # File cleared but AGENT_API_KEY env still resolves a token; we
                    # can't self-recover. Operator must rotate the env value.
                    _log.error(
                        "edge_session_unauthorized_env_token_cannot_self_recover",
                        error=str(exc),
                    )
                else:
                    _log.warning(
                        "edge_session_unauthorized_cleared_credentials",
                        error=str(exc),
                    )
            consecutive_errors += 1
            registry.mark_ping_error(str(exc))
            sleep_seconds = ping_interval_after_error(consecutive_errors)
            await sleep_until(stop, sleep_seconds)
            continue
        except CloudConnectionError as exc:
            _log.warning("edge_ping_connection_error", error=str(exc))
            feed.lost_cloud()
            consecutive_errors += 1
            registry.mark_ping_error(str(exc))
            sleep_seconds = ping_interval_after_error(consecutive_errors)
            await sleep_until(stop, sleep_seconds)
            continue

        consecutive_errors = 0
        registry.mark_ping_success()
        feed.reached_cloud()
        # A ping the cloud accepted means this instance holds the session: its cron jobs run.
        standby.request_active()
        await _reconcile_cron_standby(standby, openclaw_status)

        if time.monotonic() - last_backup_at >= _PERIODIC_STATE_BACKUP_SECONDS:
            # Periodic as well as after-stop: a machine lost abruptly never reaches the
            # backup-after-stop path, which would otherwise be the only place browser
            # sign-ins were captured.
            try:
                await back_up_browser_sign_ins(client)
                # Nothing to send, or not now, is not a failure: count the cycle as done so the
                # state-dir scan does not rerun on every ping until sign-ins appear.
                last_backup_at = time.monotonic()
            except Exception as exc:  # noqa: BLE001
                _log.warning("edge_state_backup_periodic_failed", error=str(exc)[:500])

        pending = ping.pending_command
        if pending is not None and dispatched_command_id != pending.command_id:
            received_at = datetime.now(UTC).isoformat()
            work = RemoteCommandWork(
                command_id=pending.command_id,
                command_type=pending.command_type,
                issued_at=pending.issued_at,
                received_at_iso=received_at,
                instance_id=instance_id,
                protocol_version=sess.protocol_version,
            )
            registry.set_last_dispatched_command_id(pending.command_id)
            dispatched_command_id = pending.command_id
            await command_queue.put(work)
            _log.info(
                "edge_command_enqueued",
                command_id=str(pending.command_id),
                command_type=pending.command_type,
            )

        sleep_seconds = ping_interval_success()
        await sleep_until(stop, sleep_seconds)


async def _flush_command_ack(
    *,
    pending_ack: CompletedRemoteCommand,
    client: SellerClawConnectionClient,
    creds_storage: CredentialsStorage,
    session_storage: EdgeSessionStorage,
    result_store: CommandResultStore,
    container_mgr: SupervisorContainerManager,
    activity_reader: AgentActivityReader,
    loop: asyncio.AbstractEventLoop,
    supervisor_executor: ThreadPoolExecutor,
    registry: EdgeRuntimeRegistry,
) -> bool:
    instance_id = pending_ack.work.instance_id
    openclaw_status, openclaw_error = await loop.run_in_executor(
        supervisor_executor,
        container_mgr.probe_openclaw_status,
    )
    browser_probe = await loop.run_in_executor(
        supervisor_executor,
        container_mgr.probe_browser_status,
    )
    browser_payload = _browser_ping_payload(browser_probe)
    activity_payload = agent_activity_ping_payload(await activity_reader.probe())
    result_payload = {
        "command_id": str(pending_ack.work.command_id),
        "outcome": pending_ack.outcome,
        "error": pending_ack.error,
    }
    try:
        await client.ping(
            agent_instance_id=instance_id,
            agent_version=__version__,
            protocol_version=AGENT_PROTOCOL_VERSION,
            openclaw_status=openclaw_status,
            openclaw_error=openclaw_error,
            command_result=result_payload,
            browser=browser_payload,
            agent_activity=activity_payload,
            config_version=read_applied_config_version(),
            openclaw_version=OPENCLAW_VERSION,
            whatsapp=get_whatsapp_status_monitor().latest_payload(),
            ai_subscription=_ai_subscription_payload(),
        )
    except CloudAgentSuspendedError:
        _log.warning("edge_ping_ack_suspended")
        registry.mark_ping_error("agent_suspended")
        return False
    except CloudSessionInvalidatedError as exc:
        _log.warning("edge_ping_ack_session_invalidated", error=str(exc))
        session_storage.clear()
        await result_store.clear_pending_ack()
        registry.mark_ping_error(str(exc))
        return False
    except CloudAuthError as exc:
        if getattr(exc, "status_code", None) == 401:
            session_storage.clear()
            creds_storage.clear()
            await result_store.clear_pending_ack()
            await _stop_openclaw_token_revoked(
                loop=loop,
                supervisor_executor=supervisor_executor,
                container_mgr=container_mgr,
                openclaw_status=openclaw_status,
            )
        _log.warning("edge_ping_ack_auth_error", error=str(exc))
        registry.mark_ping_error(str(exc))
        return False
    except CloudConnectionError as exc:
        _log.warning("edge_ping_ack_failed", error=str(exc))
        registry.mark_ping_error(str(exc))
        return False

    return True
