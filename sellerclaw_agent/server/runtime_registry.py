from __future__ import annotations

from dataclasses import dataclass, field
from datetime import UTC, datetime
from threading import Lock
from typing import Any
from uuid import UUID

_registry: EdgeRuntimeRegistry | None = None


def install_runtime_registry(registry: EdgeRuntimeRegistry | None) -> None:
    global _registry  # noqa: PLW0603
    _registry = registry


def get_runtime_registry() -> EdgeRuntimeRegistry | None:
    return _registry


@dataclass
class TaskRuntimeState:
    alive: bool = True
    last_success_at: datetime | None = None
    consecutive_errors: int = 0
    last_error: str | None = None
    #: The cloud's ``detail.code`` of the last error, when it named one (``agent_runs_in_cloud``…).
    last_error_code: str | None = None
    restart_count: int = 0
    current_command_id: str | None = None
    sse_connected: bool = False


@dataclass
class LastCommandState:
    command_type: str
    outcome: str
    error: str | None
    finished_at: datetime


@dataclass
class EdgeRuntimeRegistry:
    """Thread-safe snapshot of edge background task health (ping, executor, SSE, monitors).

    The four tasks below are always in ``/health``; every other loop joins with :meth:`add_task`
    when the watchdog starts it.
    """

    _lock: Lock = field(default_factory=Lock, repr=False)
    _tasks: dict[str, TaskRuntimeState] = field(
        default_factory=lambda: {
            "ping_loop": TaskRuntimeState(),
            "command_executor": TaskRuntimeState(),
            "chat_sse": TaskRuntimeState(),
            "hooks_sse": TaskRuntimeState(),
        },
    )
    _last_dispatched_command_id: UUID | None = field(default=None, repr=False)
    _last_command: LastCommandState | None = field(default=None, repr=False)

    def add_task(self, name: str) -> None:
        with self._lock:
            self._tasks.setdefault(name, TaskRuntimeState())

    def mark_task_alive(self, name: str, *, alive: bool) -> None:
        with self._lock:
            self._tasks[name].alive = alive

    def mark_ping_success(self) -> None:
        with self._lock:
            s = self._tasks["ping_loop"]
            s.last_success_at = datetime.now(tz=UTC)
            s.consecutive_errors = 0
            s.last_error = None
            s.last_error_code = None
            s.alive = True

    def mark_ping_error(self, message: str, *, code: str | None = None) -> None:
        """Record a failed ping / connect; ``code`` is the cloud's ``detail.code`` when it gave one
        (the CLI reads it from ``/health`` to tell "runs in the cloud" from a network error)."""
        with self._lock:
            s = self._tasks["ping_loop"]
            s.consecutive_errors += 1
            s.last_error = message[:500]
            s.last_error_code = code
            s.alive = True

    def forget_previous_sign_in(self) -> None:
        """A new sign-in starts over: the ping errors and the last command (a ``disconnect`` when the
        agent moved away) belonged to another token."""
        with self._lock:
            s = self._tasks["ping_loop"]
            s.consecutive_errors = 0
            s.last_error = None
            s.last_error_code = None
            self._last_command = None

    def mark_executor_command(self, *, command_id: UUID | None) -> None:
        with self._lock:
            self._tasks["command_executor"].current_command_id = (
                str(command_id) if command_id is not None else None
            )

    def mark_command_finished(
        self,
        *,
        command_type: str,
        outcome: str,
        error: str | None,
    ) -> None:
        """Record the outcome of the most recently executed remote command.

        Surfaces command-level failures (e.g. server-side manifest errors) to
        the status panel — otherwise they live only in ``command_history.jsonl``
        and the user has no clue why the agent didn't start.
        """
        finished_at = datetime.now(tz=UTC)
        with self._lock:
            self._last_command = LastCommandState(
                command_type=command_type,
                outcome=outcome,
                error=(error[:500] if error else None),
                finished_at=finished_at,
            )
            executor = self._tasks["command_executor"]
            if outcome == "completed":
                executor.last_error = None
                executor.last_success_at = finished_at
            else:
                executor.last_error = (
                    f"{command_type} {outcome}"
                    + (f": {error[:400]}" if error else "")
                )

    def mark_sse_connected(self, connected: bool) -> None:
        with self._lock:
            self._tasks["chat_sse"].sse_connected = connected

    def mark_hooks_sse_connected(self, connected: bool) -> None:
        with self._lock:
            self._tasks["hooks_sse"].sse_connected = connected

    def get_last_dispatched_command_id(self) -> UUID | None:
        with self._lock:
            return self._last_dispatched_command_id

    def set_last_dispatched_command_id(self, command_id: UUID | None) -> None:
        with self._lock:
            self._last_dispatched_command_id = command_id

    def increment_restart(self, name: str) -> None:
        with self._lock:
            self._tasks[name].restart_count += 1

    def snapshot_tasks(self) -> dict[str, dict[str, Any]]:
        with self._lock:
            out: dict[str, dict[str, Any]] = {}
            for key, st in self._tasks.items():
                out[key] = {
                    "alive": st.alive,
                    "last_success_at": st.last_success_at.isoformat() if st.last_success_at else None,
                    "consecutive_errors": st.consecutive_errors,
                    "last_error": st.last_error,
                    "last_error_code": st.last_error_code,
                    "restart_count": st.restart_count,
                    "current_command_id": st.current_command_id,
                    "connected": st.sse_connected
                    if key in ("chat_sse", "hooks_sse")
                    else None,
                }
            return out

    def snapshot_last_command(self) -> dict[str, Any] | None:
        with self._lock:
            lc = self._last_command
            if lc is None:
                return None
            return {
                "command_type": lc.command_type,
                "outcome": lc.outcome,
                "error": lc.error,
                "finished_at": lc.finished_at.isoformat(),
            }
