"""What this machine knows about the cloud's copies of its sign-ins (browser, WhatsApp).

The cloud keeps one copy of each per owner, and whichever machine works for them writes it. The
SHA-256 of the copy last sent or taken here tells later whether another machine wrote a newer one:
the cloud hands back exactly the bytes it was given.

Kept in one file with the sign-in the copies were last compared for, so an ordinary restart
downloads nothing. The token itself is never written there, only a short hash of it.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import os
import threading
from collections.abc import Awaitable, Callable
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, Final, Literal

import structlog

_log = structlog.get_logger(__name__)

COPIES_FILE_NAME: Final[str] = "state_restored_after_connect.json"

SignInKind = Literal["browser", "whatsapp"]
BROWSER: Final[SignInKind] = "browser"
WHATSAPP: Final[SignInKind] = "whatsapp"

#: Stands where the hash of the copy last seen would: none was, and there may be one.
_OWED: Final[str] = "owed"

#: Makes this machine's copy; None when it has no such sign-in.
BuildCopy = Callable[[], bytes | None]
SendCopy = Callable[[bytes], Awaitable[Any]]

#: The entries are written from the event loop and from the restore's thread.
_WRITING = threading.Lock()


async def build_and_send(build: BuildCopy, send: SendCopy) -> bytes | None:
    """Returns what the cloud took."""
    copy = await asyncio.to_thread(build)
    return None if copy is None or await send(copy) is False else copy


def token_fingerprint(token: str) -> str:
    return hashlib.sha256(token.encode("utf-8")).hexdigest()[:16]


class SignInCopies:
    def __init__(self, data_dir: Path) -> None:
        self._path = data_dir / COPIES_FILE_NAME

    def compared_for(self, token: str) -> bool:
        """The cloud's copies were looked at since this sign-in; only this machine writes them now.

        Not while one is owed: a new container starts without the sign-ins of the old one."""
        entries = self._read()
        looked = entries.get("token_fingerprint") == token_fingerprint(token)
        return looked and _OWED not in _copies(entries).values()

    def mark_compared(self, token: str) -> None:
        def change(entries: dict[str, Any]) -> None:
            entries["token_fingerprint"] = token_fingerprint(token)
            entries["restored_at"] = datetime.now(UTC).isoformat()
            # Still owed is only what nobody wants here (a clean start).
            entries["copies"] = {kind: None if seen == _OWED else seen for kind, seen in _copies(entries).items()}

        self._update(change)

    def remember(self, kind: SignInKind, copy: bytes | None) -> None:
        """``copy`` is what the cloud holds now; None when it was asked and had nothing."""
        self._note(kind, None if copy is None else hashlib.sha256(copy).hexdigest())

    def owe(self, kind: SignInKind) -> None:
        """This machine has no such sign-in and is about to ask: until it is answered, whatever the
        cloud holds counts as newer than what appears here meanwhile."""
        self._note(kind, _OWED)

    def knows(self, kind: SignInKind) -> bool:
        """False on a machine that never sent, took or asked for one: it cannot tell who is newer."""
        return kind in _copies(self._read())

    def is_newer(self, kind: SignInKind, copy: bytes | None) -> bool:
        """Another machine wrote ``copy`` after this one last sent or took it."""
        if copy is None or not self.knows(kind):
            return False
        return _copies(self._read())[kind] != hashlib.sha256(copy).hexdigest()

    def _note(self, kind: SignInKind, seen: str | None) -> None:
        def change(entries: dict[str, Any]) -> None:
            entries["copies"] = {**_copies(entries), kind: seen}

        self._update(change)

    def _read(self) -> dict[str, Any]:
        try:
            raw = json.loads(self._path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return {}
        return raw if isinstance(raw, dict) else {}

    def _update(self, change: Callable[[dict[str, Any]], None]) -> None:
        with _WRITING:
            entries = self._read()
            change(entries)
            tmp = self._path.with_suffix(".json.tmp")
            try:
                tmp.write_text(json.dumps(entries), encoding="utf-8")
                os.replace(tmp, self._path)
            except OSError as exc:
                _log.warning("sign_in_copies_write_failed", error=str(exc)[:300])


def _copies(entries: dict[str, Any]) -> dict[str, Any]:
    copies = entries.get("copies")
    return copies if isinstance(copies, dict) else {}
