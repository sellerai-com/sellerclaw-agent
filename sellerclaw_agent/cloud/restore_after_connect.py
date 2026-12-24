"""Browser sign-ins and the WhatsApp session of an owner whose agent moves between machines.

The entrypoint brings both back at container start (``restore_state``), but only when a token is
already on disk, and only what the disk lacks. The owner moving the agent to a computer signs in
later, and that computer may still hold the files from before the agent moved away: the cloud's copy
was written since by the machine that worked meanwhile. So the first accepted ``connect`` of a
sign-in asks for the copies: one written by another machine since replaces what is on disk;
otherwise the disk is the newest and stays (see ``SignInCopies``).

Once per sign-in, so a reconnect after a network blip does not download again. Only while OpenClaw
is stopped: files must not change under a running gateway and browser. START waits for it, but not
for long: the cloud expects a command answer within 60 s, so after :data:`START_WAIT_S` the agent
starts without it.

Until the copies were compared, this machine's own do not go up (:meth:`PostConnectRestore.upload`):
an older one would replace the only newer one.
"""

from __future__ import annotations

import asyncio
import math
import threading
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from functools import partial
from pathlib import Path
from typing import Final, Protocol

import structlog

from sellerclaw_agent.cloud.agent_bearer import resolve_agent_bearer_token_from_data_dir
from sellerclaw_agent.cloud.restore_state import MayWrite, bring_sign_ins, cloud_has_newer
from sellerclaw_agent.cloud.sign_in_copies import (
    BuildCopy,
    SendCopy,
    SignInCopies,
    SignInKind,
    build_and_send,
)
from sellerclaw_agent.cloud.state_backup import default_openclaw_state_dir

_log = structlog.get_logger(__name__)

#: How long a START command waits for a restore in progress before starting without it.
START_WAIT_S: Final[float] = 40.0
#: An upload may be part of a STOP the cloud waits for, so it does not wait long for the cloud's copy
#: to be compared; that goes on by itself, and after a failure it is asked again a while later.
COMPARE_WAIT_S: Final[float] = 30.0
COMPARE_RETRY_S: Final[float] = 300.0


class BringSignIns(Protocol):
    def __call__(self, token: str, *, state_dir: Path, copies: SignInCopies, may_write: MayWrite) -> bool: ...


@dataclass
class _Restore:
    token: str
    openclaw_starts: bool = False
    abandoned: bool = False


class PostConnectRestore:
    """One restore at a time, started by the ping loop on the first connect of a sign-in."""

    def __init__(
        self,
        *,
        data_dir: Path,
        state_dir: Path | None = None,
        bring: BringSignIns = bring_sign_ins,
        cloud_is_ahead: Callable[[str, SignInCopies], bool] = cloud_has_newer,
    ) -> None:
        self._data_dir = data_dir
        self._copies = SignInCopies(data_dir)
        self._state_dir = state_dir
        self._bring = bring
        self._cloud_is_ahead = cloud_is_ahead
        self._restore: _Restore | None = None
        self._task: asyncio.Task[None] | None = None
        self._writing = threading.Lock()
        self._comparing = asyncio.Lock()
        self._comparison: tuple[str, asyncio.Task[bool]] | None = None
        #: The sign-in whose uploads wait, and until when on this process's clock.
        self._held: tuple[str, float] | None = None

    def maybe_start(self, *, token: str | None, openclaw_status: str) -> bool:
        """Start the restore in the background when this sign-in has not had one; True when started."""
        if not token or self._is_running():
            return False
        if openclaw_status in ("running", "starting"):
            # A reconnect with the agent already up: nothing may be written under it.
            return False
        if self._copies.compared_for(token):
            return False
        self._restore = _Restore(token)
        self._task = asyncio.create_task(self._run(self._restore), name="post_connect_restore")
        return True

    async def wait(self, timeout_s: float = START_WAIT_S) -> bool:
        """Wait for a restore in progress; False when it is still running after ``timeout_s``."""
        task, restore = self._task, self._restore
        if task is None or restore is None or task.done():
            return True
        try:
            await asyncio.wait_for(asyncio.shield(task), timeout=timeout_s)
        except TimeoutError:
            # What is missing may still arrive; the files OpenClaw now starts on stay as they are.
            restore.openclaw_starts = True
            _log.warning("post_connect_restore_still_running_starting_anyway", waited_s=timeout_s)
            return False
        return True

    def abandon(self) -> None:
        """Somebody else signs in here: nothing of the previous account lands on this disk any more."""
        with self._writing:
            if self._restore is not None:
                self._restore.abandoned = True
        self._task = None
        self._comparison = None

    async def upload(
        self,
        kind: SignInKind,
        build: BuildCopy,
        send: SendCopy,
    ) -> bytes | None:
        """Send this machine's copy to the cloud; None when there is none, or it has to wait."""
        token = self._token()
        if token is not None and not await self._holds_the_newest(token):
            return None

        async def send_as_built(copy: bytes) -> object:
            # Read while one account was signed in, it never goes to another one's cloud.
            return await send(copy) if self._token() == token else False

        sent = await build_and_send(build, send_as_built)
        if sent is not None:
            self._copies.remember(kind, sent)
        return sent

    def _token(self) -> str | None:
        return resolve_agent_bearer_token_from_data_dir(self._data_dir)

    def _is_running(self) -> bool:
        return self._task is not None and not self._task.done()

    async def _holds_the_newest(self, token: str) -> bool:
        """No other machine wrote a copy this one has not seen."""
        async with self._comparing:
            if self._is_running():
                return False
            if self._copies.compared_for(token):
                return True
            if self._held is not None and self._held[0] == token and time.monotonic() < self._held[1]:
                return False
            if self._comparison is None or self._comparison[0] != token:
                look = asyncio.to_thread(self._cloud_is_ahead, token, self._copies)
                self._comparison = (token, asyncio.create_task(look, name="sign_in_copies_comparison"))
            try:
                newer = await asyncio.wait_for(asyncio.shield(self._comparison[1]), timeout=COMPARE_WAIT_S)
            except TimeoutError:
                return False
            except Exception as exc:  # noqa: BLE001 - asked again later; the copy in the cloud stays
                self._comparison = None
                self._held = (token, time.monotonic() + COMPARE_RETRY_S)
                _log.warning("sign_in_copies_not_compared", error=str(exc)[:300] or type(exc).__name__)
                return False
            self._comparison = None
            if newer:
                # Taken over on the next connect with OpenClaw stopped.
                self._held = (token, math.inf)
                _log.warning("sign_in_upload_held_back_cloud_copy_is_newer")
                return False
            self._copies.mark_compared(token)
            return True

    async def _run(self, restore: _Restore) -> None:
        try:
            settled = await asyncio.to_thread(
                self._bring,
                restore.token,
                state_dir=self._state_dir or default_openclaw_state_dir(),
                copies=self._copies,
                may_write=partial(self._may_write, restore),
            )
        except Exception as exc:  # noqa: BLE001 - a failed restore leaves the agent signed out, never down
            _log.warning("post_connect_restore_failed", error=str(exc)[:500])
            return
        if settled and not restore.abandoned:
            self._copies.mark_compared(restore.token)
            _log.info("post_connect_restore_finished")

    @contextmanager
    def _may_write(self, restore: _Restore, replacing: bool) -> Iterator[bool]:
        with self._writing:
            yield not (restore.abandoned or (replacing and restore.openclaw_starts))


_restore: PostConnectRestore | None = None


def install_post_connect_restore(restore: PostConnectRestore | None) -> None:
    global _restore  # noqa: PLW0603
    _restore = restore


def get_post_connect_restore() -> PostConnectRestore | None:
    return _restore


async def upload_copy(kind: SignInKind, build: BuildCopy, send: SendCopy) -> bytes | None:
    """:meth:`PostConnectRestore.upload` of the running agent server."""
    if _restore is None:
        return await build_and_send(build, send)
    return await _restore.upload(kind, build, send)
