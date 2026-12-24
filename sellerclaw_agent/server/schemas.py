from __future__ import annotations

from datetime import datetime
from typing import Any, Literal
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field


class ManifestWebSearch(BaseModel):
    """Monolith computes BYOK vs corporate; the manifest only toggles tool availability.

    ``enabled`` is required: when a caller supplies a ``web_search`` block it must state
    the toggle explicitly (legacy provider/api_key wire fields are ignored, never persisted).
    """

    model_config = ConfigDict(extra="ignore")

    enabled: bool


class GetManifestResponse(BaseModel):
    """Response body for ``GET /manifest``."""

    manifest: dict[str, Any]
    version: str


class ConnectRequest(BaseModel):
    """Credentials for SellerClaw ``POST /auth/login``."""

    email: str = Field(..., min_length=1)
    password: str = Field(..., min_length=1)


class AuthStatusResponse(BaseModel):
    """Whether the agent has stored cloud credentials (tokens are never exposed)."""

    connected: bool
    user_id: UUID | None = None
    user_email: str | None = None
    user_name: str | None = None
    connected_at: str | None = None


class SignInRequest(BaseModel):
    """A finished sign-in handed to ``POST /auth/token``: what ``/agent/auth/device/token`` answered."""

    agent_token: str = Field(..., pattern=r"^sca_[A-Za-z0-9_-]+$")
    user_id: UUID
    user_email: str = Field(..., min_length=1)
    user_name: str


class ActivityReason(BaseModel):
    """What the agent is busy with: a kind of OpenClaw's (``cron-run``, ``reply``…), ``session-run``
    or ``command`` (a cloud command such as a restart), and how many of it."""

    kind: str
    count: int


class RunningSession(BaseModel):
    session_key: str
    agent_id: str
    age_seconds: float | None


class ActivityResponse(BaseModel):
    """Answer of ``GET /activity``: may this container be stopped now?"""

    state: Literal["busy", "idle", "stopped", "starting", "unknown"]
    #: Nothing is running and no scheduled run is due within ten minutes.
    safe_to_update: bool
    reasons: list[ActivityReason] = []
    #: ``None`` while OpenClaw cannot be asked.
    running: list[RunningSession] | None = None
    idle_seconds: float | None = None
    next_scheduled_run_at: datetime | None = None
    error: str | None = None


class PauseReady(BaseModel):
    """Nothing runs and nothing new starts until ``expires_at``: stop the container before it."""

    status: Literal["ready"] = "ready"
    suspension_id: str
    expires_at: datetime


class PauseBusy(BaseModel):
    status: Literal["busy"] = "busy"
    reasons: list[ActivityReason]
    retry_after_seconds: int


class PauseStopped(BaseModel):
    status: Literal["stopped"] = "stopped"


class PauseUnknown(BaseModel):
    status: Literal["unknown"] = "unknown"
    error: str


class ResumeRequest(BaseModel):
    suspension_id: str = Field(..., min_length=1)


class ResumeResponse(BaseModel):
    status: Literal["running"] = "running"


class DeviceStartResponse(BaseModel):
    """Device authorization session started (SellerClaw /auth/device/code)."""

    device_code: str
    user_code: str
    verification_uri: str
    expires_in: int
    interval: int


class DevicePollResponse(BaseModel):
    """Poll result for device authorization."""

    status: Literal["pending", "completed"]
    auth: AuthStatusResponse | None = None


class DisconnectResponse(BaseModel):
    status: str


class MoveHereResponse(BaseModel):
    """``moving`` — the cloud machine hands over once this computer connects; ``moved`` — there was
    no cloud machine to wait for; ``already_here``."""

    status: Literal["moving", "moved", "already_here"]


class CommandHistoryEntry(BaseModel):
    """One command received by the agent from SellerClaw."""

    command_id: str
    command_type: str
    issued_at: str
    received_at: str
    executed_at: str | None = None
    outcome: str | None = None
    error: str | None = None


class CommandHistoryResponse(BaseModel):
    entries: list[CommandHistoryEntry]


class OpenClawStatusResponse(BaseModel):
    """Runtime status for the OpenClaw gateway (supervisord / legacy API shape)."""

    status: str
    container_name: str | None = None
    container_id: str | None = None
    image: str | None = None
    uptime_seconds: float | None = None
    ports: dict[str, int] | None = None
    error: str | None = None


class OpenClawCommandResponse(BaseModel):
    """Result of ``POST /openclaw/start|stop|restart`` (non-rejected)."""

    outcome: str
    error: str | None = None


class SaveManifestResponse(BaseModel):
    """Response body for ``POST /manifest``."""

    status: str
    manifest_path: str
    version: str


class SaveManifestRequest(BaseModel):
    """Request body for the generic v2 manifest (``POST /manifest``).

    Nested ``llm`` / ``agents`` / ``channels`` blocks are kept loosely typed and
    validated downstream by :func:`bundle_manifest_from_mapping`; this schema only
    enforces the top-level required fields (``user_id``, ``llm``, ``agents``).
    """

    model_config = ConfigDict(extra="ignore")

    user_id: UUID
    agent_api_base_path: str
    proxy_url: str = ""
    web_search: ManifestWebSearch | None = None
    llm: dict[str, Any]
    agents: dict[str, Any]
    channels: dict[str, Any]

    def to_mapping(self) -> dict[str, object]:
        """Plain dict for `bundle_manifest_from_mapping` / JSON persistence.

        ``web_search`` is omitted entirely when absent so the parser applies its
        disabled-by-default; when present only the ``enabled`` toggle round-trips.
        """
        mapping: dict[str, object] = {
            "user_id": str(self.user_id),
            "agent_api_base_path": self.agent_api_base_path,
            "proxy_url": self.proxy_url,
            "llm": self.llm,
            "agents": self.agents,
            "channels": self.channels,
        }
        if self.web_search is not None:
            mapping["web_search"] = {"enabled": self.web_search.enabled}
        return mapping
