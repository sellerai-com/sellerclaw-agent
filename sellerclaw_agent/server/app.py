from __future__ import annotations

import asyncio
import contextlib
import functools
import os
from collections.abc import AsyncIterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Annotated, Any

from fastapi import APIRouter, Body, Depends, FastAPI, HTTPException, Query
from pydantic import ValidationError
from starlette.responses import Response

from sellerclaw_agent.bundle import GatewayArchivePayload, build_gateway_archive
from sellerclaw_agent.bundle.builder import BundleBuilder
from sellerclaw_agent.bundle.manifest import GenericManifest, bundle_manifest_from_mapping
from sellerclaw_agent.cloud.auth_client import AgentAuthResult, SellerClawAuthClient
from sellerclaw_agent.cloud.connection_state import EdgeSessionStorage
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
from sellerclaw_agent.cloud.exceptions import (
    CloudAuthError,
    CloudConnectionError,
    CloudDevicePollTerminalError,
    CloudMoveRefusedError,
)
from sellerclaw_agent.cloud.service import AuthStatus, CloudAuthService
from sellerclaw_agent.cloud.settings import get_sellerclaw_web_url
from sellerclaw_agent.cloud.state_owner import StateOwner
from sellerclaw_agent.cloud.supervisor_manager import (
    REJECT_ALREADY_RUNNING,
    SupervisorContainerManager,
    create_supervisor_manager,
    write_runtime_env,
)
from sellerclaw_agent.server.command_history import CommandHistoryStorage
from sellerclaw_agent.server.deps import require_local_api_key
from sellerclaw_agent.server.local_api_key import get_local_api_key
from sellerclaw_agent.server import (
    account_change,
    activity_routes,
    ai_subscription_routes,
    cron_routes,
    details_routes,
    media_upload,
)
from sellerclaw_agent.server.event_feed import EventFeed, get_event_feed, install_event_feed
from sellerclaw_agent.server.secrets_store import get_secrets
from sellerclaw_agent.server.schemas import (
    AuthStatusResponse,
    CommandHistoryEntry,
    CommandHistoryResponse,
    ConnectRequest,
    DevicePollResponse,
    DeviceStartResponse,
    DisconnectResponse,
    GetManifestResponse,
    MoveHereResponse,
    OpenClawCommandResponse,
    OpenClawStatusResponse,
    SaveManifestRequest,
    SaveManifestResponse,
    SignInRequest,
)
from sellerclaw_agent.server.storage import ManifestStorage


def _edge_ping_enabled() -> bool:
    raw = (os.environ.get("SELLERCLAW_EDGE_PING", "1") or "").strip().lower()
    return raw in {"1", "true", "yes", "on"}


def _unified_stream_enabled() -> bool:
    """Use the single ``/agent/stream`` channel (default) instead of two separate SSE streams.

    Set ``SELLERCLAW_UNIFIED_STREAM=0`` to fall back to the legacy chat+hooks streams without a
    redeploy (e.g. if the cloud hasn't shipped ``/agent/stream`` yet).
    """
    raw = (os.environ.get("SELLERCLAW_UNIFIED_STREAM", "1") or "").strip().lower()
    return raw in {"1", "true", "yes", "on"}


@asynccontextmanager
async def _app_lifespan(_app: FastAPI) -> AsyncIterator[None]:
    _ = _app
    from sellerclaw_agent.logging_setup import configure_agent_logging

    configure_agent_logging()
    data_dir = _get_data_dir()
    storage = ManifestStorage(data_dir)  # noqa: F841
    get_local_api_key(data_dir)

    # Refresh the sellerclaw-cli config on boot. Two cases to cover after a
    # container restart (save()/clear() handle live transitions, this covers
    # the cold path where neither fires):
    #   1. interactive sign-in left ``agent_token.json`` on disk;
    #   2. managed-agent provisioning passed only the ``AGENT_API_KEY`` env var
    #      (no stored file) — the CLI still needs the same token to talk to the
    #      API from exec-tool inside the container.
    _existing_creds = CredentialsStorage(data_dir).load()
    if _existing_creds is not None:
        from sellerclaw_agent.cloud.cli_config import write_cli_config

        write_cli_config(token=_existing_creds.agent_token)
    else:
        _env_token = (os.environ.get("AGENT_API_KEY") or "").strip()
        if _env_token:
            from sellerclaw_agent.cloud.cli_config import write_cli_config

            write_cli_config(token=_env_token)

    StateOwner(data_dir).remember_signed_in()

    stop = asyncio.Event()
    background_holders: list[dict[str, Any]] = []
    supervisor_executor: ThreadPoolExecutor | None = None
    # Not a watched task: whatever becomes of the owner's list of events, the agent is healthy.
    feed = EventFeed(data_dir / "events.json") if _edge_ping_enabled() else EventFeed()
    install_event_feed(feed)
    feed_saver = asyncio.create_task(feed.run(stop), name="event_feed")
    if _edge_ping_enabled():
        from sellerclaw_agent.cloud.chat_listener import run_edge_chat_sse_loop
        from sellerclaw_agent.cloud.hooks_listener import run_edge_hooks_sse_loop
        from sellerclaw_agent.cloud.unified_listener import run_edge_unified_sse_loop
        from sellerclaw_agent.server.edge_commands import (
            CommandResultStore,
            RemoteCommandWork,
            run_edge_command_executor_loop,
        )
        from sellerclaw_agent.server.ping_loop import run_edge_ping_loop
        from sellerclaw_agent.server.runtime_registry import EdgeRuntimeRegistry, install_runtime_registry
        from sellerclaw_agent.server.task_watchdog import start_watched_background

        registry = EdgeRuntimeRegistry()
        install_runtime_registry(registry)
        from sellerclaw_agent.cloud.restore_after_connect import (
            PostConnectRestore,
            install_post_connect_restore,
        )

        # Browser sign-ins and WhatsApp for an agent that signed in after the container started
        # (a fresh install taking over from the cloud): the ping loop starts it on its first connect.
        install_post_connect_restore(PostConnectRestore(data_dir=data_dir))
        command_queue: asyncio.Queue[RemoteCommandWork] = asyncio.Queue(maxsize=8)
        result_store = CommandResultStore()
        supervisor_executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix="sellerclaw_supervisor")
        _app.state.supervisor_executor = supervisor_executor

        background_holders.append(
            start_watched_background(
                lambda: run_edge_ping_loop(
                    stop,
                    command_queue=command_queue,
                    result_store=result_store,
                    supervisor_executor=supervisor_executor,
                    registry=registry,
                ),
                name="ping_loop",
                stop=stop,
                registry=registry,
            ),
        )
        background_holders.append(
            start_watched_background(
                lambda: run_edge_command_executor_loop(
                    stop=stop,
                    command_queue=command_queue,
                    result_store=result_store,
                    supervisor_executor=supervisor_executor,
                    registry=registry,
                ),
                name="command_executor",
                stop=stop,
                registry=registry,
            ),
        )
        if _unified_stream_enabled():
            # Single connection carrying both chat and hooks (halves per-agent SSE connections).
            background_holders.append(
                start_watched_background(
                    lambda: run_edge_unified_sse_loop(stop, registry=registry),
                    name="unified_sse",
                    stop=stop,
                    registry=registry,
                ),
            )
        else:
            background_holders.append(
                start_watched_background(
                    lambda: run_edge_chat_sse_loop(stop, registry=registry),
                    name="chat_sse",
                    stop=stop,
                    registry=registry,
                ),
            )
            background_holders.append(
                start_watched_background(
                    lambda: run_edge_hooks_sse_loop(stop, registry=registry),
                    name="hooks_sse",
                    stop=stop,
                    registry=registry,
                ),
            )
        from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient
        from sellerclaw_agent.cloud.restore_after_connect import upload_copy
        from sellerclaw_agent.cloud.sign_in_copies import WHATSAPP
        from sellerclaw_agent.cloud.state_backup import default_openclaw_state_dir
        from sellerclaw_agent.cloud.whatsapp_channel import get_whatsapp_status_monitor
        from sellerclaw_agent.cloud.whatsapp_session_backup import (
            WhatsappSessionBackupLoop,
            install_whatsapp_session_backup_loop,
            whatsapp_disconnected_in,
        )

        # WhatsApp channel state for the ping, refreshed off the ping path (the gateway can stall).
        whatsapp_monitor = get_whatsapp_status_monitor()
        background_holders.append(
            start_watched_background(
                lambda: whatsapp_monitor.run(stop),
                name="whatsapp_status",
                stop=stop,
                registry=registry,
            ),
        )
        # The owner's own ChatGPT / Claude plan (when connected on this machine): sign-in and limits
        # for the ping, and the status file the plugin holds turns on while the plan is used up.
        from sellerclaw_agent.subscription.monitor import (
            AiSubscriptionMonitor,
            install_ai_subscription_monitor,
        )

        ai_subscription_monitor = AiSubscriptionMonitor(data_dir=data_dir)
        install_ai_subscription_monitor(ai_subscription_monitor)
        background_holders.append(
            start_watched_background(
                lambda: ai_subscription_monitor.run(stop),
                name="ai_subscription_status",
                stop=stop,
                registry=registry,
            ),
        )
        # Cloud copy of the linked WhatsApp session, so a recreated machine needs no new QR.
        manifests = ManifestStorage(data_dir)

        def _whatsapp_disconnected() -> bool:
            try:
                if _saved_before_this_sign_in(manifests.manifest_path, data_dir):
                    # The agent worked elsewhere since: the owner may have linked WhatsApp there.
                    return False
                return whatsapp_disconnected_in(manifests.load())
            except (OSError, ValueError):  # a manifest being rewritten: decide next tick
                return False

        whatsapp_session_backup = WhatsappSessionBackupLoop(
            state_dir=default_openclaw_state_dir(),
            cloud=SellerClawConnectionClient(credentials_storage=CredentialsStorage(data_dir)),
            owner_disconnected=_whatsapp_disconnected,
            upload_copy=functools.partial(upload_copy, WHATSAPP),
        )
        install_whatsapp_session_backup_loop(whatsapp_session_backup)
        background_holders.append(
            start_watched_background(
                lambda: whatsapp_session_backup.run(stop),
                name="whatsapp_session_backup",
                stop=stop,
                registry=registry,
            ),
        )
    else:
        from sellerclaw_agent.server.runtime_registry import install_runtime_registry

        install_runtime_registry(None)
    try:
        yield
    finally:
        # Best-effort: notify the cloud that this agent is going offline so the UI
        # marks the connection as disconnected immediately (chat becomes unavailable)
        # instead of waiting for the ping-timeout sweep. Tokens are kept so the next
        # `./setup.sh start` can reconnect without re-login.
        await _notify_cloud_going_offline(data_dir)

        stop.set()
        feed_saver.cancel()
        await feed.close()
        install_event_feed(None)
        from sellerclaw_agent.cloud.restore_after_connect import install_post_connect_restore
        from sellerclaw_agent.server.runtime_registry import install_runtime_registry

        install_runtime_registry(None)
        install_post_connect_restore(None)
        for holder in background_holders:
            task = holder.get("task")
            if isinstance(task, asyncio.Task) and not task.done():
                task.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await task
        if supervisor_executor is not None:
            _app.state.supervisor_executor = None
            supervisor_executor.shutdown(wait=False, cancel_futures=True)


def _saved_before_this_sign_in(path: Path, data_dir: Path) -> bool:
    try:
        return path.stat().st_mtime_ns < CredentialsStorage(data_dir).credentials_path.stat().st_mtime_ns
    except FileNotFoundError:
        return False


_GOING_OFFLINE_TIMEOUT_SECONDS = 5.0


async def _notify_cloud_going_offline(data_dir: Path) -> None:
    """Send a graceful disconnect to the cloud so the agent shows offline immediately.

    Best-effort: any failure is logged and swallowed so it can't block shutdown.
    """
    import structlog

    log = structlog.get_logger(__name__)
    try:
        session = EdgeSessionStorage(data_dir).load()
    except Exception as exc:  # noqa: BLE001
        log.warning("edge_going_offline_session_load_failed", error=str(exc))
        return
    if session is None:
        return
    try:
        from sellerclaw_agent.cloud.connection_client import SellerClawConnectionClient

        client = SellerClawConnectionClient(credentials_storage=CredentialsStorage(data_dir))
        await asyncio.wait_for(
            client.disconnect(
                agent_instance_id=session.agent_instance_id,
                revoke_tokens=False,
            ),
            timeout=_GOING_OFFLINE_TIMEOUT_SECONDS,
        )
        log.info("edge_going_offline_notified", agent_instance_id=str(session.agent_instance_id))
    except Exception as exc:  # noqa: BLE001
        log.warning("edge_going_offline_notify_failed", error=str(exc))


def _get_data_dir() -> Path:
    return Path(os.environ.get("SELLERCLAW_DATA_DIR", "/data"))


def get_storage() -> ManifestStorage:
    return ManifestStorage(_get_data_dir())


def _strip_local_secrets_from_manifest_view(data: dict[str, Any]) -> dict[str, Any]:
    out = dict(data)
    out.pop("gateway_token", None)
    out.pop("hooks_token", None)
    return out


def get_command_history_storage() -> CommandHistoryStorage:
    return CommandHistoryStorage(_get_data_dir())


def get_cloud_auth_service() -> CloudAuthService:
    data_dir = _get_data_dir()
    return CloudAuthService(
        auth_client=SellerClawAuthClient(),
        credentials_storage=CredentialsStorage(data_dir),
        session_storage=EdgeSessionStorage(data_dir),
    )


def get_openclaw_manager() -> SupervisorContainerManager:
    return create_supervisor_manager()


def _load_saved_bundle_manifest(storage: ManifestStorage) -> GenericManifest:
    data = storage.load()
    if data is None:
        raise HTTPException(
            status_code=404,
            detail={"code": "manifest_not_found", "message": "manifest not saved yet"},
        )
    try:
        return bundle_manifest_from_mapping(data)
    except (TypeError, ValueError) as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc


def _openclaw_reject_message(code: str) -> str:
    if code == REJECT_ALREADY_RUNNING:
        return "OpenClaw is already running; use POST /openclaw/restart instead."
    return code


app = FastAPI(title="SellerClaw Agent", lifespan=_app_lifespan)
control_plane = APIRouter(dependencies=[Depends(require_local_api_key)])


@app.get("/health")
async def health() -> dict[str, Any]:
    """Liveness/readiness-style snapshot for the agent process and edge tasks."""
    from sellerclaw_agent.server.runtime_registry import get_runtime_registry

    registry = get_runtime_registry()
    data_dir = _get_data_dir()
    from sellerclaw_agent.cloud.agent_bearer import resolve_agent_bearer_token_from_data_dir

    creds = CredentialsStorage(data_dir).load()
    sess = EdgeSessionStorage(data_dir).load()
    bearer = resolve_agent_bearer_token_from_data_dir(data_dir)
    mgr = get_openclaw_manager()
    detail = await asyncio.to_thread(mgr.get_status_detail)

    session_payload = {
        "connected": creds is not None and sess is not None,
        "signed_in": bearer is not None,
        "agent_instance_id": str(sess.agent_instance_id) if sess else None,
    }
    openclaw_payload = {
        "status": detail.get("status"),
        "container_id": detail.get("container_id"),
        "uptime_seconds": detail.get("uptime_seconds"),
        "error": detail.get("error"),
    }
    if registry is None:
        return {
            "status": "healthy",
            "edge_ping_enabled": False,
            "tasks": {},
            "openclaw": openclaw_payload,
            "session": session_payload,
            "last_command": None,
        }

    tasks = registry.snapshot_tasks()
    last_command = registry.snapshot_last_command()
    if not tasks["ping_loop"]["alive"]:
        overall = "unhealthy"
    elif not session_payload["connected"] or not all(task["alive"] for task in tasks.values()):
        overall = "degraded"
    else:
        overall = "healthy"

    return {
        "status": overall,
        "edge_ping_enabled": True,
        "tasks": tasks,
        "openclaw": openclaw_payload,
        "session": session_payload,
        "last_command": last_command,
        "now": get_event_feed().now(),
    }


def _forget_previous_sign_in() -> None:
    """A new sign-in (or a sign-out) starts over: the last ping error belonged to the old token.

    Without this ``login`` could read a refusal the previous account got (``agent_runs_in_cloud``)
    before the ping loop has tried the new token once.
    """
    from sellerclaw_agent.server.runtime_registry import get_runtime_registry

    registry = get_runtime_registry()
    if registry is not None:
        registry.forget_previous_sign_in()


def _supervisor_executor() -> ThreadPoolExecutor | None:
    """The one thread the cloud's commands run on; None without the edge tasks."""
    return getattr(app.state, "supervisor_executor", None)


async def _signed_in(
    result: AgentAuthResult, *, service: CloudAuthService, manager: SupervisorContainerManager
) -> AuthStatusResponse:
    """Every way to sign in ends here."""
    try:
        status = await account_change.sign_in(
            result,
            service=service,
            manager=manager,
            data_dir=_get_data_dir(),
            supervisor=_supervisor_executor(),
        )
    except account_change.PreviousAccountInTheWayError as exc:
        raise HTTPException(
            status_code=500,
            detail={
                "code": "previous_account_in_the_way",
                "message": (
                    "The previous account's agent could not be cleared off this computer. "
                    "Restart SellerClaw on it and sign in again."
                ),
            },
        ) from exc
    _forget_previous_sign_in()
    return _to_response(status)


def _to_response(s: AuthStatus) -> AuthStatusResponse:
    return AuthStatusResponse(
        connected=s.connected,
        user_id=s.user_id,
        user_email=s.user_email,
        user_name=s.user_name,
        connected_at=s.connected_at,
    )


@control_plane.get("/manifest", response_model=GetManifestResponse)
def get_manifest(
    storage: Annotated[ManifestStorage, Depends(get_storage)],
) -> GetManifestResponse:
    loaded = storage.load_with_version()
    if loaded is None:
        raise HTTPException(
            status_code=404,
            detail={"code": "manifest_not_found", "message": "manifest not saved yet"},
        )
    data, version = loaded
    return GetManifestResponse(manifest=_strip_local_secrets_from_manifest_view(data), version=version)


@control_plane.post("/auth/device/start", response_model=DeviceStartResponse)
async def auth_device_start(
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
) -> DeviceStartResponse:
    try:
        result = await service.start_device_flow()
    except CloudAuthError as exc:
        raise HTTPException(status_code=401, detail=str(exc)) from exc
    except CloudConnectionError as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc
    base = get_sellerclaw_web_url()
    local_uri = f"{base}/auth/device?code={result.user_code}"
    return DeviceStartResponse(
        device_code=result.device_code,
        user_code=result.user_code,
        verification_uri=local_uri,
        expires_in=result.expires_in,
        interval=result.interval,
    )


@control_plane.get("/auth/device/poll", response_model=DevicePollResponse)
async def auth_device_poll(
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
    manager: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
    device_code: str = Query(..., min_length=1),
) -> DevicePollResponse:
    try:
        result = await service.poll_device_flow(device_code=device_code)
    except CloudAuthError as exc:
        raise HTTPException(status_code=401, detail=str(exc)) from exc
    except CloudDevicePollTerminalError as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    except CloudConnectionError as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc
    if result is None:
        return DevicePollResponse(status="pending", auth=None)
    return DevicePollResponse(status="completed", auth=await _signed_in(result, service=service, manager=manager))


@control_plane.post("/auth/connect", response_model=AuthStatusResponse)
async def auth_connect(
    body: ConnectRequest,
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
    manager: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> AuthStatusResponse:
    try:
        result = await service.log_in(email=body.email, password=body.password)
    except CloudAuthError as exc:
        raise HTTPException(status_code=401, detail=str(exc)) from exc
    except CloudConnectionError as exc:
        raise HTTPException(status_code=502, detail=str(exc)) from exc
    return await _signed_in(result, service=service, manager=manager)


@control_plane.post("/auth/token", response_model=AuthStatusResponse)
async def auth_token(
    body: Annotated[dict[str, Any], Body()],
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
    manager: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> AuthStatusResponse:
    """Take a sign-in the SellerClaw desktop program made before this agent was installed."""
    try:
        sign_in = SignInRequest.model_validate(body)
    except ValidationError as exc:
        # Our own answer names the fields only: FastAPI's would quote the body, token included.
        fields = ", ".join(sorted({str(error["loc"][0]) for error in exc.errors()}))
        raise HTTPException(
            status_code=422,
            detail={"code": "invalid_sign_in", "message": f"Missing or malformed: {fields}."},
        ) from None
    result = AgentAuthResult(
        agent_token=sign_in.agent_token,
        user_id=sign_in.user_id,
        user_email=sign_in.user_email,
        user_name=sign_in.user_name,
    )
    return await _signed_in(result, service=service, manager=manager)


@control_plane.get("/auth/status", response_model=AuthStatusResponse)
def auth_status(
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
) -> AuthStatusResponse:
    return _to_response(service.get_status())


@control_plane.post("/auth/disconnect", response_model=DisconnectResponse)
async def auth_disconnect(
    service: Annotated[CloudAuthService, Depends(get_cloud_auth_service)],
    manager: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> DisconnectResponse:
    await account_change.sign_out(
        service=service, manager=manager, data_dir=_get_data_dir(), supervisor=_supervisor_executor()
    )
    _forget_previous_sign_in()
    return DisconnectResponse(status="ok")


def get_connection_client() -> SellerClawConnectionClient:
    return SellerClawConnectionClient(credentials_storage=CredentialsStorage(_get_data_dir()))


@control_plane.post("/hosting/move-here", response_model=MoveHereResponse)
async def hosting_move_here(
    client: Annotated[SellerClawConnectionClient, Depends(get_connection_client)],
) -> MoveHereResponse:
    """Ask the cloud to move the owner's agent to this computer (``sellerclaw-agent login`` asks first).

    The cloud machine keeps working until this one connects, then switches off; the ping loop's
    next ``connect`` is what completes the move.
    """
    try:
        status = await client.move_here()
    except CloudMoveRefusedError as exc:
        raise HTTPException(
            status_code=409 if exc.status_code == 409 else 502,
            detail={"code": exc.code or "move_refused", "message": str(exc)},
        ) from exc
    except CloudAuthError as exc:
        raise HTTPException(
            status_code=401,
            detail={"code": "not_signed_in", "message": str(exc)},
        ) from exc
    except CloudConnectionError as exc:
        raise HTTPException(
            status_code=502,
            detail={"code": "cloud_error", "message": str(exc)},
        ) from exc
    return MoveHereResponse(status=status)


@control_plane.get("/commands/history", response_model=CommandHistoryResponse)
def get_command_history(
    storage: Annotated[CommandHistoryStorage, Depends(get_command_history_storage)],
) -> CommandHistoryResponse:
    entries: list[CommandHistoryEntry] = []
    for raw in storage.load():
        try:
            entries.append(CommandHistoryEntry.model_validate(raw))
        except ValueError:
            continue
    return CommandHistoryResponse(entries=entries)


@control_plane.get("/openclaw/status", response_model=OpenClawStatusResponse)
def openclaw_status(
    mgr: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> OpenClawStatusResponse:
    detail = mgr.get_status_detail()
    return OpenClawStatusResponse.model_validate(detail)


@control_plane.post("/openclaw/start", response_model=OpenClawCommandResponse)
def openclaw_start(
    storage: Annotated[ManifestStorage, Depends(get_storage)],
    mgr: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> OpenClawCommandResponse:
    manifest = _load_saved_bundle_manifest(storage)
    outcome, err = mgr.start(manifest)
    if outcome == "rejected":
        code = err or "rejected"
        raise HTTPException(
            status_code=409,
            detail={"code": code, "message": _openclaw_reject_message(code)},
        )
    return OpenClawCommandResponse(outcome=outcome, error=err)


@control_plane.post("/openclaw/stop", response_model=OpenClawCommandResponse)
def openclaw_stop(
    mgr: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> OpenClawCommandResponse:
    outcome, err = mgr.stop()
    return OpenClawCommandResponse(outcome=outcome, error=err)


@control_plane.post("/openclaw/restart", response_model=OpenClawCommandResponse)
def openclaw_restart(
    storage: Annotated[ManifestStorage, Depends(get_storage)],
    mgr: Annotated[SupervisorContainerManager, Depends(get_openclaw_manager)],
) -> OpenClawCommandResponse:
    manifest = _load_saved_bundle_manifest(storage)
    outcome, err = mgr.restart(manifest)
    if outcome == "rejected":
        code = err or "rejected"
        raise HTTPException(
            status_code=409,
            detail={"code": code, "message": _openclaw_reject_message(code)},
        )
    return OpenClawCommandResponse(outcome=outcome, error=err)


@control_plane.post("/manifest", response_model=SaveManifestResponse)
def save_manifest(
    body: SaveManifestRequest,
    storage: Annotated[ManifestStorage, Depends(get_storage)],
) -> SaveManifestResponse:
    mapping = body.to_mapping()
    try:
        manifest = bundle_manifest_from_mapping(mapping)
    except (TypeError, ValueError) as exc:
        raise HTTPException(status_code=400, detail=str(exc)) from exc
    path, version = storage.save(mapping)
    bundle_volume_path = Path(
        os.environ.get("OPENCLAW_BUNDLE_VOLUME_PATH", "/opt/config-bundle")
    )
    write_runtime_env(bundle_volume_path, proxy_url=manifest.resolved_proxy_url)
    return SaveManifestResponse(
        status="ok",
        manifest_path=str(path),
        version=version,
    )


@control_plane.get("/bundle/archive")
def download_bundle_archive(
    storage: Annotated[ManifestStorage, Depends(get_storage)],
) -> Response:
    """Return gzip tar of OpenClaw config + workspaces built from the last saved manifest.

    The control plane should ``POST /manifest`` first so storage contains the latest mapping.
    """
    manifest = _load_saved_bundle_manifest(storage)
    builder = BundleBuilder()
    sec = get_secrets(_get_data_dir())
    result = builder.build(
        manifest,
        gateway_token=sec.gateway_token,
        hooks_token=sec.hooks_token,
        data_dir=_get_data_dir(),
    )
    archive_bytes = build_gateway_archive(
        GatewayArchivePayload(
            openclaw_config=result.openclaw_config,
            workspaces=result.workspaces,
            shared_skills=result.shared_skills,
            created_at=result.created_at,
        )
    )
    return Response(
        content=archive_bytes,
        media_type="application/gzip",
        headers={"Content-Disposition": 'attachment; filename="config-bundle.tar.gz"'},
    )


app.include_router(control_plane)
app.include_router(media_upload.router)
app.include_router(cron_routes.router)
app.include_router(activity_routes.router)
app.include_router(details_routes.router)
app.include_router(details_routes.plugin_router)
app.include_router(ai_subscription_routes.owner_router)
app.include_router(ai_subscription_routes.plugin_router)
