"""Terminal onboarding CLI for SellerClaw Agent (talks to local Agent Server only)."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
import webbrowser
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Literal

import httpx
from rich.console import Console
from rich.markup import escape
from rich.panel import Panel
from rich.progress import Progress, SpinnerColumn, TextColumn
from rich.prompt import Confirm, Prompt
from rich.table import Table
from rich.theme import Theme

from sellerclaw_agent.cli_subscription import ai_panel_row, ai_state, ai_status_lines, choose_ai_source
from sellerclaw_agent.cli_watch import load_manifest_from_disk, run_status_watch
from sellerclaw_agent.http_clients import sync_client

try:
    import questionary
    from questionary import Style as _QStyle
except ImportError:  # pragma: no cover - optional dependency fallback
    questionary = None  # type: ignore[assignment]
    _QStyle = None  # type: ignore[assignment]

_THEME = Theme(
    {
        "info": "cyan",
        "success": "bold green",
        "warning": "bold yellow",
        "error": "bold red",
        "hint": "dim",
        "label": "bold",
    },
)

__all__ = ["agent_base_url", "agent_root", "main", "parse_command"]

_cli_local_api_key_cache: str | None = None
_VALID_AGENT_ENVS = ("local", "staging", "production")


def _clear_local_control_plane_key_cache() -> None:
    """Reset cached local API key (tests)."""
    global _cli_local_api_key_cache
    _cli_local_api_key_cache = None


def _require_agent_env() -> str:
    """Return ``AGENT_ENV`` value, or raise with a clear message (no fallback)."""
    profile = (os.environ.get("AGENT_ENV") or "").strip()
    if not profile:
        msg = (
            "AGENT_ENV is not set. Run ./setup.sh (default env: production) "
            "or export AGENT_ENV=local|staging|production."
        )
        raise RuntimeError(msg)
    if profile not in _VALID_AGENT_ENVS:
        msg = (
            f"Invalid AGENT_ENV='{profile}'. "
            f"Expected one of: {', '.join(_VALID_AGENT_ENVS)}."
        )
        raise RuntimeError(msg)
    return profile


def _compose_profile_env_file(agent_dir: Path) -> Path:
    """Resolve ``.env.<profile>``. Errors out when ``AGENT_ENV`` is unset or file is missing."""
    profile = _require_agent_env()
    path = agent_dir / f".env.{profile}"
    if not path.is_file():
        msg = f"Environment file not found: {path}"
        raise RuntimeError(msg)
    return path


def _compose_env_file_args(agent_dir: Path) -> list[str]:
    return ["--env-file", str(_compose_profile_env_file(agent_dir))]


def _local_data_dir(agent_dir: Path) -> Path:
    """Directory holding ``secrets.json``.

    Two installs, two layouts:

    * repo checkout — ``<agent_dir>/data``, the host side of the compose bind mount, so the
      CLI on the host and the server in the container read the very same file;
    * one-command install — the CLI runs *inside* the container (``docker exec``), where the
      package lives at ``/app`` and the data volume is mounted elsewhere. ``SELLERCLAW_DATA_DIR``
      (``/data``, set by the image/run command) is then the only correct answer; deriving the
      path from the package location would create a second, empty secrets file and every
      control-plane call would 401.
    """
    env_dir = (os.environ.get("SELLERCLAW_DATA_DIR") or "").strip()
    return Path(env_dir) if env_dir else agent_dir / "data"


def _ensure_local_api_key(agent_dir: Path) -> str:
    """Return the local control-plane API key (same rules as the agent ``secrets.json`` flow).

    Delegates to ``load_or_create_secrets`` under :func:`_local_data_dir` so CLI and server
    share ``secrets.json`` (and migrate legacy ``local_api_key`` once).
    """
    from sellerclaw_agent.server.secrets_store import load_or_create_secrets

    return load_or_create_secrets(_local_data_dir(agent_dir)).local_api_key


def _local_control_plane_auth_headers(base_url: str) -> dict[str, str]:
    """Bearer for control-plane routes, read from the on-disk key shared with the container.

    ``base_url`` is kept for backwards compatibility but is no longer used for a
    network bootstrap call — the CLI and the container read the exact same file.
    """
    del base_url  # unused: the file-based flow avoids an HTTP round-trip.
    global _cli_local_api_key_cache
    if _cli_local_api_key_cache is None:
        _cli_local_api_key_cache = _ensure_local_api_key(agent_root())
    return {"Authorization": f"Bearer {_cli_local_api_key_cache}"}


def _console() -> Console:
    return Console(theme=_THEME)


def agent_root() -> Path:
    """Directory containing ``docker-compose.yml`` (sellerclaw-agent package parent)."""
    return Path(__file__).resolve().parent.parent


def agent_base_url() -> str:
    """Base URL of the Agent Server (mapped host port in docker-compose)."""
    return "http://127.0.0.1:8001"


def _installed_from_repo() -> bool:
    """True for a git checkout, False for the one-command install.

    ``docker-compose.yml`` sits next to the package in the repo and is absent from the
    runtime image, where the CLI is reached through ``docker exec`` by the
    ``sellerclaw-agent`` wrapper that ``install.sh`` writes.
    """
    return (agent_root() / "docker-compose.yml").is_file()


def _cli_hint(command: str = "") -> str:
    """How to invoke this CLI, phrased for the way it was installed."""
    prefix = "./setup.sh" if _installed_from_repo() else "sellerclaw-agent"
    return f"{prefix} {command}".rstrip()


_QUESTIONARY_STYLE = (
    _QStyle(
        [
            ("qmark", "fg:#00afff bold"),
            ("question", "bold"),
            ("pointer", "fg:#00afff bold"),
            ("highlighted", "fg:#00afff bold"),
            ("selected", "fg:#00ff87 bold"),
            ("answer", "fg:#00afff bold"),
            ("instruction", "fg:#808080 italic"),
        ],
    )
    if _QStyle is not None
    else None
)


def _select_option(
    console: Console,
    title: str,
    options: list[tuple[str, str]],
    *,
    default_value: str | None = None,
) -> str:
    """Arrow-key select menu. Falls back to numbered Rich prompt without TTY."""
    if questionary is not None and sys.stdin.isatty():
        choices = [
            questionary.Choice(title=label, value=value) for value, label in options
        ]
        default_choice = None
        if default_value is not None:
            for c in choices:
                if c.value == default_value:
                    default_choice = c
                    break
        answer = questionary.select(
            title,
            choices=choices,
            default=default_choice,
            style=_QUESTIONARY_STYLE,
            instruction="(use ↑/↓ and Enter)",
            qmark="›",
        ).ask()
        if answer is None:
            raise SystemExit(1)
        return str(answer)

    console.print(f"\n[label]{title}[/label]\n")
    for idx, (_value, label) in enumerate(options, start=1):
        console.print(f"  [info]{idx}[/info]  {label}")
    console.print()
    choices = [str(i) for i in range(1, len(options) + 1)]
    default_idx = "1"
    if default_value is not None:
        for i, (value, _label) in enumerate(options, start=1):
            if value == default_value:
                default_idx = str(i)
                break
    picked = Prompt.ask("Your choice", choices=choices, default=default_idx)
    return options[int(picked) - 1][0]


def _confirm(console: Console, question: str, *, default: bool = True) -> bool:
    """Yes/no prompt with arrow-friendly UI when possible."""
    if questionary is not None and sys.stdin.isatty():
        answer = questionary.confirm(
            question,
            default=default,
            style=_QUESTIONARY_STYLE,
            qmark="›",
            auto_enter=False,
        ).ask()
        if answer is None:
            raise SystemExit(1)
        return bool(answer)
    return Confirm.ask(question, default=default, console=console)


def _active_env_label() -> str:
    """Human-readable label for the current environment (never guesses a default).

    Repo checkout: the ``AGENT_ENV`` profile name. One-command install: there are no
    profile files at all, so name the cloud the container is actually pointed at.
    """
    profile = (os.environ.get("AGENT_ENV") or "").strip()
    if profile:
        return profile
    return (os.environ.get("SELLERCLAW_API_URL") or "").strip() or "<unset>"


def parse_command(argv: list[str]) -> str:
    """First CLI argument as command name; default ``setup``."""
    if not argv:
        return "setup"
    if argv[0] in ("-h", "--help", "help"):
        return "help"
    return argv[0]


# ---------------------------------------------------------------------------
# Docker Compose helpers
# ---------------------------------------------------------------------------

def _docker_compose_prefix() -> list[str] | None:
    if shutil.which("docker") is None:
        return None
    version_check = subprocess.run(
        ["docker", "compose", "version"],
        capture_output=True,
        text=True,
        check=False,
    )
    if version_check.returncode == 0:
        return ["docker", "compose"]
    return None


def _diagnose_compose_failure(output: str) -> tuple[str, list[str]]:
    """Map raw compose stderr/stdout to a short problem title and a list of hints."""
    lo = output.lower()
    if (
        "failed to do request" in lo
        or "dial tcp" in lo
        or "i/o timeout" in lo
        or "tls handshake timeout" in lo
        or "connection refused" in lo
        or "network is unreachable" in lo
    ) and ("failed to solve" in lo or "failed to resolve source" in lo or "pull access denied" in lo or "manifests" in lo):
        return (
            "Could not download the Docker base image.",
            [
                "Check that this machine has Internet access (try: curl -I https://ghcr.io).",
                "If you're on a corporate network or VPN, allow outbound HTTPS to ghcr.io "
                "and docker.io, or configure a proxy for Docker "
                "(https://docs.docker.com/network/proxy/).",
                "If the image exists locally already, pull it once manually: "
                "docker pull ghcr.io/openclaw/openclaw:2026.4.15",
            ],
        )
    if "no such host" in lo or ("lookup" in lo and "dial tcp" in lo):
        return (
            "DNS lookup failed while pulling a Docker image.",
            [
                "Check /etc/resolv.conf and that your DNS server is reachable.",
                "If you're behind a VPN/proxy, make sure DNS is routed correctly.",
                "Retry: ./setup.sh",
            ],
        )
    if "toomanyrequests" in lo or "rate limit" in lo:
        return (
            "Docker registry rate limit reached.",
            [
                "Wait a few minutes and try again.",
                "Authenticate with Docker Hub / GHCR to raise the limit: docker login ghcr.io",
            ],
        )
    if "unauthorized" in lo or "pull access denied" in lo or "requested access to the resource is denied" in lo:
        return (
            "Access to the Docker image was denied.",
            [
                "Log in to the registry: docker login ghcr.io",
                "Make sure your account has permission to pull the image.",
            ],
        )
    if "no space left" in lo:
        return (
            "Ran out of disk space while building or pulling images.",
            [
                "Free disk space (images cache: docker system df; clean: docker system prune -a --volumes).",
                "Retry: ./setup.sh",
            ],
        )
    if "permission denied" in lo and ("docker.sock" in lo or "/var/run/docker" in lo):
        return (
            "Docker daemon refused the connection (permissions).",
            [
                "Add your user to the 'docker' group: sudo usermod -aG docker $USER (then re-login).",
                "Or run ./setup.sh with sudo.",
            ],
        )
    if "cannot connect to the docker daemon" in lo:
        return (
            "Docker daemon is not running.",
            [
                "Start it: sudo systemctl start docker",
                "Verify: docker info",
            ],
        )
    if "port is already allocated" in lo or "address already in use" in lo:
        return (
            "A required port is already in use on this machine.",
            [
                "Stop the process using port 8001 / 7788 / 6080, or change the host port mapping in docker-compose.yml.",
                "To see listeners: sudo lsof -iTCP -sTCP:LISTEN -n -P",
            ],
        )
    return ("Docker Compose failed while building or starting the container.", [])


def _print_generic_failure(
    console: Console,
    *,
    stage: str,
    reason: str,
    hints: list[str] | None = None,
) -> None:
    """Render a red panel with a clear stage + reason + optional actionable hints."""
    lines = [
        f"[error]Step failed:[/error] {escape(stage)}",
        f"[error]Reason:[/error] {escape(reason or 'unknown')}",
    ]
    if hints:
        lines.append("")
        lines.append("[label]What to try:[/label]")
        for h in hints:
            lines.append(f"  • {escape(h)}")
    console.print(
        Panel(
            "\n".join(lines),
            border_style="red",
            expand=False,
            padding=(1, 2),
        ),
    )


def _logs_hint() -> str:
    """How to read the agent's log, phrased for the way it was installed."""
    return "docker compose logs server" if _installed_from_repo() else "sellerclaw-agent logs"


def _print_cloud_verification_failure(console: Console, reason: str) -> None:
    _print_generic_failure(
        console,
        stage="Verifying connection to SellerClaw cloud",
        reason=reason,
        hints=[
            "Check your internet connection.",
            f"Agent log: {_logs_hint()}",
            f"Check status: {_cli_hint('status')}",
            f"Retry: {_cli_hint('login')}",
        ],
    )


def _print_start_failure(console: Console, base_url: str) -> None:
    _print_generic_failure(
        console,
        stage="Step 2 of 3 — starting SellerClaw",
        reason=f"The agent did not start responding at {base_url}/health in time.",
        hints=[
            "Check container logs: docker compose logs server",
            "Make sure port 8001 on 127.0.0.1 is not taken by another process.",
            "If the first build was killed/interrupted, rerun: ./setup.sh",
        ],
    )


def _print_compose_failure(
    console: Console,
    *,
    stage: str,
    output: str,
) -> None:
    title, hints = _diagnose_compose_failure(output)
    lines = [
        f"[error]Step failed:[/error] {escape(stage)}",
        f"[error]Reason:[/error] {escape(title)}",
    ]
    if hints:
        lines.append("")
        lines.append("[label]What to try:[/label]")
        for h in hints:
            lines.append(f"  • {escape(h)}")
    tail = [ln for ln in (output or "").strip().splitlines()[-12:] if ln.strip()]
    if tail:
        lines.append("")
        lines.append("[hint]Docker output (last lines):[/hint]")
        for ln in tail:
            lines.append(f"  [hint]{escape(ln)}[/hint]")
    console.print(
        Panel(
            "\n".join(lines),
            border_style="red",
            expand=False,
            padding=(1, 2),
        ),
    )


def _run_compose(
    agent_dir: Path,
    *compose_args: str,
    console: Console,
    status_text: str | None = None,
    extra_env: dict[str, str] | None = None,
    stage: str | None = None,
) -> int:
    prefix = _docker_compose_prefix()
    if prefix is None:
        console.print(
            "[error]Docker Compose v2 is required but not found.[/error]\n"
            "[hint]Install: https://docs.docker.com/compose/install/[/hint]",
        )
        return 1
    try:
        env_file_args = _compose_env_file_args(agent_dir)
    except RuntimeError as exc:
        console.print(f"[error]{escape(str(exc))}[/error]")
        return 1
    cmd = [*prefix, *env_file_args, *compose_args]
    label = status_text or f"$ {' '.join(cmd)}"
    run_env = os.environ.copy()
    if extra_env:
        run_env.update(extra_env)
    with Progress(
        SpinnerColumn(),
        TextColumn(f"[hint]{escape(label)}[/hint]"),
        console=console,
        transient=True,
    ):
        proc = subprocess.run(
            cmd,
            cwd=agent_dir,
            check=False,
            capture_output=True,
            text=True,
            env=run_env,
        )
    if proc.returncode != 0:
        output = (proc.stderr or "") + "\n" + (proc.stdout or "")
        _print_compose_failure(
            console,
            stage=stage or "docker compose " + " ".join(compose_args),
            output=output,
        )
    return int(proc.returncode)


# ---------------------------------------------------------------------------
# Agent HTTP helpers
# ---------------------------------------------------------------------------

def _extract_error_message(response: httpx.Response) -> str:
    """Best-effort human-readable error from an HTTP response."""
    try:
        body = response.json()
    except (ValueError, json.JSONDecodeError):
        return response.text.strip() or f"HTTP {response.status_code}"
    if isinstance(body, dict):
        detail = body.get("detail")
        if isinstance(detail, str):
            return detail
        if isinstance(detail, dict) and "message" in detail:
            return str(detail["message"])
    return f"HTTP {response.status_code}"


def wait_for_agent(base_url: str, console: Console, *, timeout_s: float = 120) -> bool:
    """Poll ``GET /health`` until the Agent Server responds."""
    deadline = time.monotonic() + timeout_s
    with Progress(
        SpinnerColumn(),
        TextColumn("[hint]Waiting for Agent Server…[/hint]"),
        console=console,
        transient=True,
    ):
        with sync_client(timeout=5.0) as client:
            while time.monotonic() < deadline:
                try:
                    r = client.get(f"{base_url}/health")
                    if r.status_code == 200:
                        return True
                except httpx.RequestError:
                    pass
                time.sleep(1)
    return False


def get_auth_status(base_url: str) -> dict[str, Any]:
    headers = _local_control_plane_auth_headers(base_url)
    with sync_client(timeout=15.0) as client:
        r = client.get(f"{base_url}/auth/status", headers=headers)
        r.raise_for_status()
        body = r.json()
        if not isinstance(body, dict):
            msg = "Invalid /auth/status response"
            raise RuntimeError(msg)
        return body


def _get_health_snapshot(base_url: str) -> dict[str, Any]:
    with sync_client(timeout=5.0) as client:
        r = client.get(f"{base_url}/health")
        r.raise_for_status()
        body = r.json()
        if not isinstance(body, dict):
            msg = "Invalid /health response"
            raise RuntimeError(msg)
        return body


# Refusals of ``connect`` the ping loop reports in ``/health`` (``tasks.ping_loop.last_error_code``).
RUNS_IN_CLOUD = "agent_runs_in_cloud"
MOVE_IN_PROGRESS = "agent_move_in_progress"
RUNS_ON_COMPUTER = "agent_runs_on_computer"

_VERIFYING_TEXT = "Verifying connection to SellerClaw cloud…"
_TAKING_OVER_TEXT = "Taking over from the cloud machine…"
#: How long to wait for the cloud machine to hand the agent over to this computer.
MOVE_WAIT_S = 180.0

_MOVE_INTRO = "Your agent runs in SellerClaw's cloud right now."
_MOVE_DETAIL = (
    "The cloud machine switches off once this one takes over — your chats, memory and tasks come along."
)
_MOVE_QUESTION = "Move it to this computer?"
_STAYS_IN_CLOUD = (
    "Your agent keeps running in the cloud. To move it here later: open Hosting in SellerClaw "
    'and press "Move to your computer".'
)

#: ``login`` / ``where`` exit code: signed in, but the owner's agent keeps running in the cloud.
EXIT_RUNS_IN_CLOUD = 3
#: ``login`` / ``where`` exit code: the move to this computer is under way and finishes on its own —
#: the cloud machine has not handed over within :data:`MOVE_WAIT_S`, and this computer keeps knocking.
EXIT_MOVE_CONTINUES = 4

_MOVE_CONTINUES = (
    "Your agent is still moving to this computer. The cloud machine hands it over on its own "
    "and this computer keeps trying — nothing to do on your side."
)

Place = Literal["here", "cloud", "moving", "failed"]


@dataclass(frozen=True)
class _CloudWait:
    ok: bool
    reason: str | None
    chat_ok: bool
    #: ``tasks.ping_loop.last_error_code`` when the wait ended: why the cloud refused this agent.
    error_code: str | None


def _wait_for_cloud(
    base_url: str,
    console: Console,
    *,
    timeout_s: float = 45.0,
    stop_on: frozenset[str] = frozenset(),
    taking_over: bool = False,
) -> _CloudWait:
    """Poll ``/health`` until this agent holds a live session with the cloud.

    Live = ``session.connected`` AND ``ping_loop.last_success_at`` set. Ends early when the ping
    loop reports a refusal in ``stop_on``. While the cloud says a move to this computer is under way
    (``agent_move_in_progress`` — started from the web panel, or by :func:`_connect_here`) it waits
    up to :data:`MOVE_WAIT_S` for the cloud machine to hand over.
    """
    deadline = time.monotonic() + (max(timeout_s, MOVE_WAIT_S) if taking_over else timeout_s)
    #: A move here was under way during this wait — asked for, or reported by the cloud.
    move_under_way = taking_over
    last_error: str | None = None
    error_code: str | None = None
    session_ok = False
    ping_ok = False
    chat_ok = False
    with Progress(
        SpinnerColumn(),
        TextColumn("[hint]{task.description}[/hint]"),
        console=console,
        transient=True,
    ) as progress:
        task_id = progress.add_task(_TAKING_OVER_TEXT if taking_over else _VERIFYING_TEXT, total=None)
        while time.monotonic() < deadline:
            try:
                snap = _get_health_snapshot(base_url)
            except (httpx.RequestError, httpx.HTTPStatusError, RuntimeError) as exc:
                last_error = str(exc)
                time.sleep(1.0)
                continue

            session = snap.get("session") or {}
            tasks = snap.get("tasks") or {}
            ping = tasks.get("ping_loop") or {}
            chat = tasks.get("chat_sse") or {}

            session_ok = bool(session.get("connected"))
            ping_ok = ping.get("last_success_at") is not None
            chat_ok = bool(chat.get("connected"))
            ping_error = ping.get("last_error")
            if isinstance(ping_error, str) and ping_error.strip():
                last_error = ping_error
            raw_code = ping.get("last_error_code")
            error_code = raw_code if isinstance(raw_code, str) and raw_code else None

            if session_ok and ping_ok:
                return _CloudWait(ok=True, reason=None, chat_ok=chat_ok, error_code=None)
            if error_code in stop_on:
                return _CloudWait(ok=False, reason=last_error, chat_ok=chat_ok, error_code=error_code)
            if error_code == MOVE_IN_PROGRESS:
                move_under_way = True
                if not taking_over:
                    taking_over = True
                    deadline = max(deadline, time.monotonic() + MOVE_WAIT_S)
                    progress.update(task_id, description=_TAKING_OVER_TEXT)

            time.sleep(1.0)

    if move_under_way and error_code is None:
        # The last knock failed on the network, not on a refusal: the hand-over itself goes on in the
        # cloud, and the agent keeps knocking — the move is still under way, not failed.
        error_code = MOVE_IN_PROGRESS
    if error_code == MOVE_IN_PROGRESS:
        reason = "the cloud machine has not handed your agent over yet."
    elif not session_ok:
        reason = last_error or "edge session was not registered with the cloud in time."
    elif not ping_ok:
        reason = last_error or "no successful heartbeat with the cloud yet."
    else:
        reason = last_error or "unknown error."
    return _CloudWait(ok=False, reason=reason, chat_ok=chat_ok, error_code=error_code)


def _wait_for_cloud_live(
    base_url: str,
    console: Console,
    *,
    timeout_s: float = 45.0,
) -> tuple[bool, str | None, bool]:
    """Verify the edge agent completed a real cloud round-trip after sign-in.

    Polls ``/health`` until ``session.connected`` is true AND ``ping_loop.last_success_at``
    is set — meaning the background loop registered an edge session and successfully
    heartbeated. Returns ``(ok, error_message, chat_sse_connected)``.
    """
    result = _wait_for_cloud(base_url, console, timeout_s=timeout_s)
    return result.ok, result.reason, result.chat_ok


def _request_move_here(base_url: str) -> str:
    """``POST /hosting/move-here`` on the local agent → the cloud's answer (``moving`` / ``moved`` /
    ``already_here``). Raises ``RuntimeError`` with the cloud's message when it refuses."""
    headers = _local_control_plane_auth_headers(base_url)
    try:
        with sync_client(timeout=60.0) as client:
            r = client.post(f"{base_url}/hosting/move-here", headers=headers)
    except httpx.RequestError as exc:
        raise RuntimeError(str(exc)) from exc
    if r.status_code >= 400:
        raise RuntimeError(_extract_error_message(r))
    try:
        body = r.json()
    except ValueError:
        body = None
    status = body.get("status") if isinstance(body, dict) else None
    if not isinstance(status, str):
        raise RuntimeError("Invalid answer from the agent.")
    return status


def _connect_here(console: Console, base_url: str) -> tuple[Place, bool]:
    """Wait until this computer is the owner's agent; offer the move when it runs in the cloud.

    Returns ``(place, chat_ok)``: ``here`` — connected; ``cloud`` — the agent keeps running in
    SellerClaw's cloud (the owner said no, nobody was at the terminal to ask, or the move was
    refused); ``moving`` — the move here is under way but the cloud machine has not handed over yet
    (it finishes on its own); ``failed`` — the connection did not come up (a failure panel was printed).
    """
    waited = _wait_for_cloud(base_url, console, stop_on=frozenset({RUNS_IN_CLOUD, RUNS_ON_COMPUTER}))
    if waited.ok:
        return "here", waited.chat_ok
    if waited.error_code == MOVE_IN_PROGRESS:
        _print_move_continues(console)
        return "moving", waited.chat_ok
    if waited.error_code != RUNS_IN_CLOUD:
        _print_cloud_verification_failure(console, waited.reason or "unknown error")
        return "failed", waited.chat_ok

    console.print()
    console.print(f"[label]{escape(_MOVE_INTRO)}[/label]")
    console.print(f"[hint]{escape(_MOVE_DETAIL)}[/hint]")
    if not sys.stdin.isatty() or not _confirm(console, _MOVE_QUESTION, default=True):
        console.print(f"[warning]{escape(_STAYS_IN_CLOUD)}[/warning]")
        return "cloud", False

    try:
        moved = _request_move_here(base_url)
    except RuntimeError as exc:
        console.print(
            f"[error]Could not move your agent here: {escape(str(exc))}[/error]\n"
            "[hint]Try again from Hosting in SellerClaw: press \"Move to your computer\".[/hint]",
        )
        return "cloud", False

    waited = _wait_for_cloud(base_url, console, timeout_s=MOVE_WAIT_S, taking_over=moved == "moving")
    if waited.ok:
        console.print("[success]Your agent runs on this computer now.[/success]")
        return "here", waited.chat_ok
    if waited.error_code == MOVE_IN_PROGRESS:
        _print_move_continues(console)
        return "moving", waited.chat_ok
    _print_cloud_verification_failure(console, waited.reason or "unknown error")
    return "failed", waited.chat_ok


def _print_move_continues(console: Console) -> None:
    """The hand-over outlasted the wait: not a failure — say it goes on, and how to see it land."""
    console.print(f"[warning]{escape(_MOVE_CONTINUES)}[/warning]")
    console.print(f"[hint]Check in a minute: {escape(_cli_hint('status'))}[/hint]")


def _health_error_code(base_url: str) -> str | None:
    """Why the cloud last refused this agent (``tasks.ping_loop.last_error_code``), if it did."""
    try:
        snap = _get_health_snapshot(base_url)
    except (httpx.RequestError, httpx.HTTPStatusError, RuntimeError, ValueError):
        return None
    ping = (snap.get("tasks") or {}).get("ping_loop") or {}
    code = ping.get("last_error_code")
    return code if isinstance(code, str) and code else None


def _print_status(console: Console, base_url: str) -> int:
    try:
        s = get_auth_status(base_url)
    except httpx.ConnectError:
        console.print(
            f"[error]Agent is not reachable at {escape(base_url)}[/error]\n"
            f"[hint]Start it first: {_cli_hint('start')}[/hint]",
        )
        return 1
    except Exception as exc:  # noqa: BLE001
        console.print(f"[error]Could not reach agent: {escape(str(exc))}[/error]")
        return 1

    env_line = f"[hint]env: {escape(_active_env_label())}[/hint]"
    if s.get("connected"):
        ai_lines = "".join(f"\n{line}" for line in ai_status_lines())
        place_line = _place_status_line(_health_error_code(base_url))
        console.print(
            Panel(
                f"[success]Connected[/success] as [label]{escape(s.get('user_name') or '?')}[/label] "
                f"({escape(s.get('user_email') or '?')})\n{env_line}{place_line}{ai_lines}",
                border_style="green",
                expand=False,
            ),
        )
    else:
        console.print(
            Panel(
                f"[warning]Not connected[/warning] to SellerClaw cloud.\n"
                f"{env_line}\n"
                f"[hint]Run: {_cli_hint('login')}[/hint]",
                border_style="yellow",
                expand=False,
            ),
        )
    return 0


def _place_status_line(error_code: str | None) -> str:
    """A line for ``status`` when this computer is not the owner's agent right now."""
    if error_code == RUNS_IN_CLOUD:
        return (
            "\n[warning]Your agent runs in SellerClaw's cloud right now — this computer stands by.[/warning]"
            '\n[hint]To move it here: open Hosting in SellerClaw and press "Move to your computer".[/hint]'
        )
    if error_code == MOVE_IN_PROGRESS:
        return f"\n[warning]{escape(_TAKING_OVER_TEXT)}[/warning]"
    return ""


#: Signing out, and signing in as somebody else, stop OpenClaw before they answer.
ACCOUNT_CHANGE_TIMEOUT_S = 180.0


def _logout(console: Console, base_url: str) -> int:
    try:
        headers = _local_control_plane_auth_headers(base_url)
        with sync_client(timeout=ACCOUNT_CHANGE_TIMEOUT_S) as client:
            r = client.post(f"{base_url}/auth/disconnect", headers=headers)
            r.raise_for_status()
    except httpx.ConnectError:
        console.print(
            f"[error]Agent is not reachable at {escape(base_url)}[/error]\n"
            f"[hint]Is it running? {_cli_hint('start')}[/hint]",
        )
        return 1
    except Exception as exc:  # noqa: BLE001
        console.print(f"[error]Disconnect failed: {escape(str(exc))}[/error]")
        return 1
    console.print("[success]Disconnected from SellerClaw cloud.[/success]")
    return 0


# ---------------------------------------------------------------------------
# Auth flows
# ---------------------------------------------------------------------------

def _connect_password(console: Console, base_url: str, email: str, password: str) -> bool:
    """Return True on success, False on invalid credentials. Raise SystemExit on hard errors."""
    with Progress(
        SpinnerColumn(),
        TextColumn("[hint]Signing in…[/hint]"),
        console=console,
        transient=True,
    ):
        headers = _local_control_plane_auth_headers(base_url)
        with sync_client(timeout=ACCOUNT_CHANGE_TIMEOUT_S) as client:
            r = client.post(
                f"{base_url}/auth/connect",
                json={"email": email, "password": password},
                headers=headers,
            )
    if r.status_code == 401:
        console.print("[error]Invalid email or password.[/error]")
        return False
    if r.status_code == 502:
        console.print(
            "[error]We can't reach the SellerClaw cloud right now.[/error]\n"
            "[hint]Check your internet connection and try again. "
            "If the problem continues, please contact support.[/hint]",
        )
        raise SystemExit(1)
    if r.status_code >= 400:
        msg = _extract_error_message(r)
        console.print(f"[error]Sign-in failed: {escape(msg)}[/error]")
        raise SystemExit(1)
    r.raise_for_status()
    return True


#: Tries at getting a sign-in code while the cloud is unreachable (the local agent answers 502).
DEVICE_START_ATTEMPTS = 3
#: Pause between those tries.
DEVICE_START_RETRY_S = 3.0
#: Failed polls in a row before the waiting line says the cloud cannot be reached right now.
DEVICE_POLL_FAILURES_BEFORE_NOTICE = 3

_WAITING_FOR_CONFIRMATION = "Waiting for you to confirm in the browser…"
_WAITING_CLOUD_UNREACHABLE = "Can't reach SellerClaw right now — still waiting for you to confirm…"


def _cloud_unreachable(response: httpx.Response) -> bool:
    """The local agent's answer when its own request to the cloud failed: a blip, worth retrying."""
    return response.status_code in (502, 503, 504)


def _device_flow(console: Console, base_url: str, *, open_browser: bool = True) -> None:
    with Progress(
        SpinnerColumn(),
        TextColumn("[hint]Preparing your sign-in link…[/hint]"),
        console=console,
        transient=True,
    ):
        try:
            headers = _local_control_plane_auth_headers(base_url)
            with sync_client(timeout=60.0) as client:
                start = client.post(f"{base_url}/auth/device/start", headers=headers)
                for _retry in range(DEVICE_START_ATTEMPTS - 1):
                    if not _cloud_unreachable(start):
                        break
                    time.sleep(DEVICE_START_RETRY_S)
                    start = client.post(f"{base_url}/auth/device/start", headers=headers)
        except httpx.ConnectError:
            console.print(
                "[error]SellerClaw is not running.[/error]\n"
                f"[hint]Start it with: {_cli_hint('start')}[/hint]",
            )
            raise SystemExit(1) from None

    if start.status_code == 404:
        console.print(
            "[error]Browser sign-in isn't available right now.[/error]\n"
            "[hint]Please sign in with email and password instead.[/hint]",
        )
        raise SystemExit(1)
    if _cloud_unreachable(start):
        console.print(
            "[error]We can't reach the SellerClaw cloud right now.[/error]\n"
            "[hint]Check your internet connection and try again.[/hint]",
        )
        raise SystemExit(1)
    if start.status_code >= 400:
        msg = _extract_error_message(start)
        console.print(f"[error]Could not start browser sign-in: {escape(msg)}[/error]")
        raise SystemExit(1)

    data = start.json()
    uri = str(data.get("verification_uri", "")).strip()
    user_code = str(data.get("user_code", "")).strip()
    device_code = str(data.get("device_code", "")).strip()
    interval = int(data.get("interval") or 5)

    console.print()
    console.print(
        Panel(
            f"[label]Your confirmation code:[/label]  [bold cyan]{escape(user_code)}[/bold cyan]\n\n"
            f"Open this link in your browser and confirm the code:\n[link={uri}]{escape(uri)}[/link]",
            title="[label]Sign in with your browser[/label]",
            border_style="cyan",
            expand=False,
            padding=(1, 3),
        ),
    )
    console.print()

    # Opening a browser only makes sense on the user's own desktop. In the one-command
    # install the CLI runs inside the container, where the only browser is the agent's
    # own headless Chrome — launching it there would show the sign-in page to nobody.
    if uri and open_browser:
        try:
            webbrowser.open(uri)
            console.print(
                "[hint]We've opened your browser. Confirm the code there, then come back here.[/hint]",
            )
        except Exception:  # noqa: BLE001
            console.print("[hint]Open the link above in your browser to continue.[/hint]")
    elif uri:
        console.print("[hint]Open the link above in your browser to continue.[/hint]")

    deadline = time.monotonic() + float(data.get("expires_in") or 900)
    with Progress(
        SpinnerColumn(),
        TextColumn("[hint]{task.description}[/hint]"),
        console=console,
        transient=True,
    ) as progress:
        task_id = progress.add_task(_WAITING_FOR_CONFIRMATION, total=None)
        poll_headers = _local_control_plane_auth_headers(base_url)
        failures = 0
        with sync_client(timeout=ACCOUNT_CHANGE_TIMEOUT_S) as client:
            while time.monotonic() < deadline:
                pr: httpx.Response | None
                try:
                    pr = client.get(
                        f"{base_url}/auth/device/poll",
                        params={"device_code": device_code},
                        headers=poll_headers,
                    )
                except httpx.ConnectError:
                    console.print("[error]Lost connection to SellerClaw while waiting.[/error]")
                    raise SystemExit(1) from None
                except httpx.TimeoutException:
                    pr = None

                if pr is None or _cloud_unreachable(pr):
                    # A blip between this computer and the cloud. The code stays valid there until it
                    # expires, so a confirmation made meanwhile is picked up by the next poll.
                    failures += 1
                    if failures == DEVICE_POLL_FAILURES_BEFORE_NOTICE:
                        progress.update(task_id, description=_WAITING_CLOUD_UNREACHABLE)
                    time.sleep(max(1, interval))
                    continue
                if failures >= DEVICE_POLL_FAILURES_BEFORE_NOTICE:
                    progress.update(task_id, description=_WAITING_FOR_CONFIRMATION)
                failures = 0

                if pr.status_code >= 400:
                    msg = _extract_error_message(pr) or f"HTTP {pr.status_code}"
                    console.print(f"[error]Sign-in failed: {escape(msg)}[/error]")
                    raise SystemExit(1)

                payload = pr.json()
                if payload.get("status") == "completed":
                    console.print()
                    console.print("[success]Signed in successfully![/success]")
                    return
                if payload.get("status") != "pending":
                    msg = _extract_error_message(pr)
                    console.print(f"[error]Sign-in failed: {escape(msg)}[/error]")
                    raise SystemExit(1)
                time.sleep(max(1, interval))

    console.print(
        "[error]Sign-in timed out.[/error]\n"
        f"[hint]Run `{_cli_hint('login')}` to try again.[/hint]",
    )
    raise SystemExit(1)


def _interactive_auth(console: Console, base_url: str, *, browser_only: bool = False) -> None:
    """Sign in to the cloud.

    ``browser_only`` skips the "how would you like to sign in?" menu and goes straight to
    the browser code flow. That is the path the one-command install takes: it runs the CLI
    through ``docker exec`` with no terminal attached, where a menu (and a password prompt)
    has nobody to answer it, while a printed code and link work the same over SSH.
    """
    if browser_only:
        _device_flow(console, base_url, open_browser=False)
        return
    while True:
        method = _select_option(
            console,
            "How would you like to sign in?",
            [
                ("password", "Sign in with email and password"),
                ("browser", "Sign in with a browser link"),
            ],
            default_value="password",
        )
        console.print()

        if method == "password":
            while True:
                email = Prompt.ask("[label]Email[/label]")
                password = Prompt.ask("[label]Password[/label]", password=True)
                if _connect_password(console, base_url, email.strip(), password):
                    return
                console.print()
                if not _confirm(console, "Try again?", default=True):
                    break
                console.print()
            if not _confirm(console, "Pick a different sign-in method?", default=True):
                raise SystemExit(1)
            continue
        _device_flow(console, base_url)
        return


# ---------------------------------------------------------------------------
# Commands
# ---------------------------------------------------------------------------

def cmd_setup(console: Console) -> int:
    root = agent_root()
    base = agent_base_url()
    compose_file = root / "docker-compose.yml"
    if not compose_file.is_file():
        console.print(f"[error]docker-compose.yml not found at {escape(str(compose_file))}[/error]")
        return 1
    if _docker_compose_prefix() is None:
        console.print(
            "[error]Docker Compose v2 is required but not found.[/error]\n"
            "[hint]Install: https://docs.docker.com/compose/install/[/hint]",
        )
        return 1

    try:
        _require_agent_env()
        _compose_profile_env_file(root)
    except RuntimeError as exc:
        console.print(f"[error]{escape(str(exc))}[/error]")
        return 1

    env_label = _active_env_label()
    cloud_url = os.environ.get("SELLERCLAW_API_URL", "—")

    console.print()
    console.print(
        Panel(
            "[label]Welcome to SellerClaw[/label]\n"
            "[hint]This wizard will install SellerClaw on your computer and "
            "optionally connect it to your account.[/hint]\n"
            f"[hint]environment: {escape(env_label)}  ·  cloud: {escape(cloud_url)}[/hint]",
            border_style="cyan",
            expand=False,
            padding=(1, 3),
        ),
    )
    console.print()

    try:
        local_api_key = _ensure_local_api_key(root)
    except OSError as exc:
        console.print(f"[error]Cannot prepare local API key: {escape(str(exc))}[/error]")
        return 1

    console.print("[info]Step 1 of 3[/info]  Installing SellerClaw on your computer…")
    if (
        _run_compose(
            root,
            "up",
            "-d",
            "--build",
            "server",
            console=console,
            status_text="Preparing SellerClaw — this can take a minute the first time…",
            extra_env={"SELLERCLAW_LOCAL_API_KEY": local_api_key},
            stage="Step 1 of 3 — installing SellerClaw (docker compose up --build server)",
        )
        != 0
    ):
        return 1
    console.print("[success]  Done.[/success]\n")

    console.print("[info]Step 2 of 3[/info]  Starting SellerClaw…")
    if not wait_for_agent(base, console):
        _print_start_failure(console, base)
        return 1
    console.print("[success]  SellerClaw is running.[/success]\n")

    try:
        status = get_auth_status(base)
    except httpx.ConnectError:
        _print_start_failure(console, base)
        return 1
    except Exception as exc:  # noqa: BLE001
        _print_generic_failure(
            console,
            stage="Step 2 of 3 — verifying SellerClaw is reachable",
            reason=str(exc),
            hints=[
                "Check container logs: docker compose logs server",
                "Retry: ./setup.sh",
            ],
        )
        return 1

    if status.get("connected"):
        # /auth/status only checks that agent_token.json exists. Verify the
        # token actually works against cloud before telling the user they're
        # signed in — ping_loop self-clears creds on 401, so a stale token
        # turns connected=False on the second poll below.
        ok, reason, _ = _wait_for_cloud_live(base, console, timeout_s=20.0)
        if not ok:
            try:
                status = get_auth_status(base)
            except Exception:  # noqa: BLE001
                pass
            if not status.get("connected"):
                console.print(
                    "[warning]Saved sign-in is no longer valid — please sign in again.[/warning]\n",
                )
            else:
                console.print(
                    f"[warning]Could not verify cloud connection: "
                    f"{escape(reason or 'unknown error')}[/warning]\n",
                )

    try:
        if status.get("connected"):
            console.print(
                f"You are already signed in as "
                f"[label]{escape(status.get('user_email', '?'))}[/label].",
            )
            if not _confirm(console, "Sign in with a different account?", default=False):
                choose_ai_source(console)
                return _watch_status(console, base, root)
            console.print()

        console.print("[info]Step 3 of 3[/info]  Connect to SellerClaw")
        if not _confirm(console, "Connect to SellerClaw now?", default=True):
            console.print()
            _print_ready(console, connected=False)
            return 0

        console.print()
        _interactive_auth(console, base)

        connected = False
        try:
            st = get_auth_status(base)
            connected = bool(st.get("connected"))
            if connected:
                console.print(
                    f"\n[success]Signed in[/success] as "
                    f"[label]{escape(st.get('user_name') or '?')}[/label] "
                    f"({escape(st.get('user_email') or '?')})",
                )
        except Exception as exc:  # noqa: BLE001
            console.print(
                f"[warning]Could not refresh sign-in status: {escape(str(exc))}[/warning]",
            )

        if connected:
            place, _chat_ok = _connect_here(console, base)
            if place == "failed":
                return 1
            if place == "cloud":
                # Signed in, standing by: nothing on this computer to choose or watch yet.
                return 0
            # Chat SSE readiness is reported by the live watch panel itself,
            # so we don't print a duplicate warning here.

        if not connected:
            console.print()
            _print_ready(console, connected=False)
            return 0

        choose_ai_source(console)
        return _watch_status(console, base, root)
    except KeyboardInterrupt:
        console.print()
        console.print(
            "[hint]Setup interrupted. Container keeps running. "
            "`./setup.sh status` — snapshot, `./setup.sh stop` — stop.[/hint]",
        )
        return 0


def _watch_status(console: Console, base: str, root: Path) -> int:
    return run_status_watch(
        base,
        console,
        get_snapshot=_get_health_snapshot,
        get_manifest=lambda: load_manifest_from_disk(root / "data"),
        get_ai_row=lambda: ai_panel_row(ai_state()),
    )


def _print_ready(console: Console, *, connected: bool) -> None:
    if connected:
        console.print(
            Panel(
                "[success]SellerClaw is running and connected to your account.[/success]\n\n"
                "To stop:    [info]./setup.sh stop[/info]",
                border_style="green",
                expand=False,
                padding=(1, 3),
            ),
        )
        return
    console.print(
        Panel(
            "[warning]SellerClaw is installed but not connected to your account.[/warning]\n\n"
            "To connect: [info]./setup.sh[/info]\n"
            "To stop:    [info]./setup.sh stop[/info]",
            border_style="yellow",
            expand=False,
            padding=(1, 3),
        ),
    )


def cmd_start(console: Console) -> int:
    root = agent_root()
    try:
        local_api_key = _ensure_local_api_key(root)
    except OSError as exc:
        console.print(f"[error]Cannot prepare local API key: {escape(str(exc))}[/error]")
        return 1
    console.print("Starting SellerClaw…")
    rc = _run_compose(
        root,
        "up",
        "-d",
        "--build",
        "server",
        console=console,
        status_text="Starting SellerClaw…",
        extra_env={"SELLERCLAW_LOCAL_API_KEY": local_api_key},
        stage="start — docker compose up --build server",
    )
    if rc != 0:
        return rc
    base = agent_base_url()
    if not wait_for_agent(base, console, timeout_s=60):
        _print_start_failure(console, base)
        return 1
    console.print("[success]SellerClaw is running.[/success]")
    return 0


def cmd_stop(console: Console) -> int:
    console.print("Stopping SellerClaw…")
    rc = _run_compose(
        agent_root(),
        "down",
        console=console,
        status_text="Stopping SellerClaw…",
        stage="stop — docker compose down",
    )
    if rc == 0:
        console.print("[success]SellerClaw stopped.[/success]")
    return rc


def cmd_login(console: Console, *, browser_only: bool = False) -> int:
    """Sign in, then make sure this computer is where the agent runs.

    Exit code: ``0`` — connected, the agent runs here; :data:`EXIT_RUNS_IN_CLOUD` — signed in, but
    the agent keeps running in SellerClaw's cloud (the installer words its last message on it);
    :data:`EXIT_MOVE_CONTINUES` — the move here is under way and finishes on its own; ``1`` —
    something failed.
    """
    base = agent_base_url()
    if not wait_for_agent(base, console, timeout_s=15):
        console.print(
            f"[error]Agent is not reachable at {escape(base)}[/error]\n"
            f"[hint]Start it first: {_cli_hint('start')}[/hint]",
        )
        return 1
    _interactive_auth(console, base, browser_only=browser_only)
    return _settle_place(console, base)


def cmd_where(console: Console) -> int:
    """For the installer, when the agent was already signed in: is this computer where it runs?

    Waits for the connection like ``login`` (offering the move when the agent runs in the cloud and
    someone is at the terminal), without signing in again. Same exit codes as :func:`cmd_login`.
    """
    base = agent_base_url()
    if not wait_for_agent(base, console, timeout_s=15):
        console.print(
            f"[error]Agent is not reachable at {escape(base)}[/error]\n"
            f"[hint]Start it first: {_cli_hint('start')}[/hint]",
        )
        return 1
    return _settle_place(console, base)


def _settle_place(console: Console, base: str) -> int:
    place, chat_ok = _connect_here(console, base)
    if place == "failed":
        return 1
    if place == "cloud":
        # `_connect_here` has said where the agent runs and how to move it; a "Connected" panel
        # would only blur that.
        return EXIT_RUNS_IN_CLOUD
    if place == "moving":
        return EXIT_MOVE_CONTINUES
    if not chat_ok:
        console.print(
            "[warning]Live chat stream is not connected yet — it should come up shortly.[/warning]",
        )
    return _print_status(console, base)


def cmd_help(console: Console) -> int:
    console.print()
    console.print("[label]sellerclaw-agent[/label] [hint]— CLI for SellerClaw edge agent[/hint]\n")

    tbl = Table(show_header=False, box=None, padding=(0, 2))
    tbl.add_column("Command", style="info")
    tbl.add_column("Description")
    tbl.add_row("setup", "Install the server and connect to your account  [hint](default)[/hint]")
    tbl.add_row("start", "Start the SellerClaw container")
    tbl.add_row("stop", "Stop the SellerClaw container")
    tbl.add_row("status", "Show cloud connection status")
    tbl.add_row(
        "login",
        "Connect to your account (server must be running)  "
        "[hint]--browser: skip the menu, sign in by link[/hint]",
    )
    tbl.add_row("logout", "Disconnect from your account")
    tbl.add_row("connect", "Choose what powers the agent: SellerClaw credits or your own plan")
    tbl.add_row("connect chatgpt", "Run the agent on your own ChatGPT plan instead of credits")
    tbl.add_row("connect claude", "Run the agent on your own Claude plan instead of credits")
    tbl.add_row("disconnect", "Back to SellerClaw credits")
    tbl.add_row("help", "Show this help")
    console.print(tbl)

    console.print()
    return 0


def main() -> None:
    console = _console()
    argv = sys.argv[1:]
    cmd = parse_command(argv)
    if cmd == "help":
        raise SystemExit(cmd_help(console))
    if cmd == "setup":
        raise SystemExit(cmd_setup(console))
    if cmd == "start":
        raise SystemExit(cmd_start(console))
    if cmd == "stop":
        raise SystemExit(cmd_stop(console))
    if cmd == "status":
        raise SystemExit(_print_status(console, agent_base_url()))
    if cmd == "login":
        raise SystemExit(cmd_login(console, browser_only="--browser" in argv))
    if cmd == "where":
        # Not in `help`: the installer's question for an agent that was already signed in.
        raise SystemExit(cmd_where(console))
    if cmd == "logout":
        raise SystemExit(_logout(console, agent_base_url()))
    if cmd == "connect":
        from sellerclaw_agent.cli_subscription import cmd_connect

        raise SystemExit(cmd_connect(console, argv[1:]))
    if cmd == "disconnect":
        from sellerclaw_agent.cli_subscription import cmd_disconnect

        raise SystemExit(cmd_disconnect(console))
    console.print(
        f"[error]Unknown command: {escape(cmd)}[/error]\n"
        f"[hint]Run: {_cli_hint('help')}[/hint]",
    )
    raise SystemExit(2)
