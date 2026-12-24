from __future__ import annotations

import gzip
import os
import sys
import tarfile
import time
import zlib
from collections.abc import Callable
from contextlib import AbstractContextManager, nullcontext
from dataclasses import dataclass
from pathlib import Path
from typing import Final

import httpx

from sellerclaw_agent.cloud.agent_bearer import resolve_agent_bearer_token_from_data_dir
from sellerclaw_agent.cloud.settings import get_sellerclaw_api_url
from sellerclaw_agent.cloud.sign_in_copies import BROWSER, WHATSAPP, SignInCopies, SignInKind
from sellerclaw_agent.cloud.state_backup import (
    default_openclaw_state_dir,
    replace_browser_sign_ins,
    restore_state_backup,
    state_dir_has_restoreable_data,
)
from sellerclaw_agent.cloud.whatsapp_session_backup import (
    has_local_whatsapp_session,
    restore_whatsapp_session,
)
from sellerclaw_agent.http_clients import sync_client

#: Opened around every change on disk with "are files of this machine replaced?"; False inside means
#: the moment has passed (OpenClaw is starting on them, somebody else signs in).
MayWrite = Callable[[bool], AbstractContextManager[bool]]


#: Pauses before asking again after a network failure or a server error. Short: OpenClaw's start waits.
RETRY_PAUSES_S: Final[tuple[float, ...]] = (1.0, 3.0)

#: What unpacking raises when the copy itself is damaged, as opposed to a full or failing disk.
_DAMAGED: Final = (tarfile.TarError, gzip.BadGzipFile, zlib.error, EOFError, ValueError)


def _always(_replacing: bool) -> AbstractContextManager[bool]:
    return nullcontext(True)


def _download(token: str, path: str) -> bytes | None:
    for pause_s in RETRY_PAUSES_S:
        try:
            return _download_once(token, path)
        except httpx.TransportError:
            pass
        except httpx.HTTPStatusError as exc:
            if exc.response.status_code < 500:
                raise
        time.sleep(pause_s)
    return _download_once(token, path)


def _download_once(token: str, path: str) -> bytes | None:
    base = get_sellerclaw_api_url().rstrip("/")
    timeout = httpx.Timeout(120.0, connect=10.0)
    with sync_client(timeout=timeout) as client:
        response = client.get(f"{base}{path}", headers={"Authorization": f"Bearer {token}"})
    if response.status_code == 404:
        return None
    response.raise_for_status()
    return response.content


@dataclass(frozen=True)
class _SignIns:
    """One kind of sign-in: where the cloud keeps its copy, and how it gets on this disk."""

    kind: SignInKind
    path: str
    is_here: Callable[[Path], bool]
    restore: Callable[[Path, bytes], int]
    replace: Callable[[Path, bytes], int]


# WhatsApp first: it is small, and the one the owner notices at once.
_ALL = (
    _SignIns(
        kind=WHATSAPP,
        path="/agent/connection/whatsapp/session",
        is_here=has_local_whatsapp_session,
        restore=restore_whatsapp_session,
        replace=restore_whatsapp_session,
    ),
    _SignIns(
        kind=BROWSER,
        path="/agent/connection/state-backup",
        is_here=state_dir_has_restoreable_data,
        restore=lambda state_dir, archive: restore_state_backup(state_dir, archive).restored,
        replace=replace_browser_sign_ins,
    ),
)


def _kinds() -> tuple[_SignIns, ...]:
    """A clean start (``RESET_STATE=1``) stays clean of browser sign-ins; the WhatsApp session is the
    assistant's identity, not memory, and without it the owner would scan a new QR."""
    if (os.environ.get("RESET_STATE") or "").strip() == "1":
        return tuple(sign_ins for sign_ins in _ALL if sign_ins.kind != BROWSER)
    return _ALL


def _bring(
    sign_ins: _SignIns,
    token: str,
    *,
    state_dir: Path,
    copies: SignInCopies,
    may_write: MayWrite,
) -> bool:
    """Put the cloud's copy in place if this machine has none, or an older one. False: not now."""
    here = sign_ins.is_here(state_dir)
    if here and not copies.knows(sign_ins.kind):
        return True
    if not here:
        # Recorded before the download: if it fails, the browser OpenClaw then starts creates a fresh
        # empty profile here, and that one must not replace the only sign-ins there are.
        copies.owe(sign_ins.kind)
    archive = _download(token, sign_ins.path)
    if here and not copies.is_newer(sign_ins.kind, archive):
        return True
    if archive is not None:
        with may_write(here) as allowed:
            if not allowed:
                return False
            try:
                count = (sign_ins.replace if here else sign_ins.restore)(state_dir, archive)
            except _DAMAGED as exc:
                # It will never unpack, so it may not hold this machine's own copies back for good.
                print(f"[restore_state] {sign_ins.kind}: the cloud copy is damaged: {exc}", file=sys.stderr)
            else:
                print(f"[restore_state] {sign_ins.kind}: {count} file(s) from the cloud copy")
    copies.remember(sign_ins.kind, archive)
    return True


def bring_sign_ins(token: str, *, state_dir: Path, copies: SignInCopies, may_write: MayWrite) -> bool:
    """For a new sign-in, with OpenClaw stopped: the cloud's copies are taken where this machine has
    none, and where another machine wrote a newer one since. True once both kinds are settled."""
    return _bring_each(_kinds(), token, state_dir=state_dir, copies=copies, may_write=may_write)


def _bring_each(
    kinds: tuple[_SignIns, ...],
    token: str,
    *,
    state_dir: Path,
    copies: SignInCopies,
    may_write: MayWrite,
) -> bool:
    settled = True
    for sign_ins in kinds:
        try:
            settled &= _bring(sign_ins, token, state_dir=state_dir, copies=copies, may_write=may_write)
        except (httpx.HTTPError, OSError) as exc:
            # One kind failing must not cost the other.
            print(f"[restore_state] {sign_ins.kind} failed: {exc}", file=sys.stderr)
            settled = False
    return settled


def cloud_has_newer(token: str, copies: SignInCopies) -> bool:
    """Another machine wrote a copy this one has not seen. Nothing on disk changes."""
    return any(
        copies.knows(sign_ins.kind) and copies.is_newer(sign_ins.kind, _download(token, sign_ins.path))
        for sign_ins in _kinds()
    )


def run_restore_if_needed() -> None:
    """At container start: bring back what this machine lacks. What is on its disk stays."""
    data_dir = Path(os.environ.get("SELLERCLAW_DATA_DIR", "/data"))
    token = resolve_agent_bearer_token_from_data_dir(data_dir)
    if not token:
        return
    state_dir = default_openclaw_state_dir()
    copies = SignInCopies(data_dir)
    missing = tuple(sign_ins for sign_ins in _kinds() if not sign_ins.is_here(state_dir))
    settled = _bring_each(missing, token, state_dir=state_dir, copies=copies, may_write=_always)
    if settled and missing == _kinds():
        # A machine that started empty (every cloud machine) has just taken all there is: its first
        # connect need not ask again, and nothing holds OpenClaw's start back.
        copies.mark_compared(token)


if __name__ == "__main__":
    run_restore_if_needed()
