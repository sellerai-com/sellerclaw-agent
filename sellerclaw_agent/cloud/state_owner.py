"""Whose work is on this machine: OpenClaw's chats, memory, jobs and sign-ins, and what is kept in
the data dir next to them.

They outlive a sign-out, so that the same owner finds everything again. The user id they belong to
is kept in a small file that a sign-out leaves alone; when somebody else signs in, that is how the
previous owner's state is known to be somebody else's. A cloud machine is made for one owner and
signed in from its environment, so none of this ever runs there.
"""

from __future__ import annotations

import contextlib
import json
import os
import shutil
import sqlite3
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Final
from uuid import UUID

import structlog

from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.sign_in_copies import COPIES_FILE_NAME
from sellerclaw_agent.server.storage import ManifestStorage
from sellerclaw_agent.subscription.claude_cli import claude_config_dir, claude_home
from sellerclaw_agent.subscription.state import subscription_dir

_log = structlog.get_logger(__name__)

OWNER_FILE_NAME: Final[str] = "state_owner.json"

#: What one owner's work leaves in OpenClaw's state dir. The rest came with the image (plugins, the
#: device key) or is written anew from the owner's settings on every start.
_OWNED_STATE: Final = (
    "agents",
    "workspace-*",
    "credentials",
    "browser",
    "chrome-profile",
    "media",
    "delivery-queue*",
    "logs",
    "openclaw.json*",
    "sellerclaw-config-version",
)
_STATE_DB: Final = "openclaw.sqlite"
#: The rows of OpenClaw's database that describe the installation. Its plugin index cannot be made
#: again here (mem0 would not load), so the database is emptied around it instead of deleted.
_INSTALLATION_TABLES: Final = frozenset({"schema_meta", "config_health_entries"})
_INSTALLATION_KEYS: Final = ("plugins.installedIndex", "cron.defaultStoreKey", "config.lastTouchedAt")
_SQLITE_TIMEOUT_S: Final = 15.0

#: Chrome and OpenClaw's helpers may write for a moment after they were told to stop.
_REMOVE_ATTEMPTS: Final = 5
_REMOVE_PAUSE_S: Final = 0.5


class StateOwner:
    def __init__(self, data_dir: Path) -> None:
        self._data_dir = data_dir
        self._path = data_dir / OWNER_FILE_NAME

    def load(self) -> UUID | None:
        """None when nobody is on record: then nothing here can be told to be somebody else's."""
        try:
            raw = json.loads(self._path.read_text(encoding="utf-8"))
            return UUID(str(raw["user_id"]))
        except (OSError, ValueError, KeyError, TypeError):
            return None

    def remember(self, user_id: UUID) -> None:
        if self.load() == user_id:
            return
        self._data_dir.mkdir(parents=True, exist_ok=True)
        tmp = self._path.with_suffix(".json.tmp")
        tmp.write_text(json.dumps({"user_id": str(user_id)}), encoding="utf-8")
        os.replace(tmp, self._path)

    def remember_signed_in(self) -> None:
        """At start: whoever is signed in here is the owner, also after an update from a version that
        kept no record. Never keeps the agent from starting."""
        stored = CredentialsStorage(self._data_dir).load()
        if stored is None:
            return
        try:
            self.remember(stored.user_id)
        except OSError as exc:
            _log.warning("state_owner_not_recorded", error=str(exc)[:300])


def forget_owner_state(*, data_dir: Path, state_dir: Path) -> None:
    """Leave the machine as a new installation has it. OpenClaw and the browser must be stopped.

    Raises ``OSError`` or ``sqlite3.Error`` when something could not be removed.
    """
    for path in _owned_paths(data_dir, state_dir):
        _remove(path)
    _empty_state_db(state_dir / "state" / _STATE_DB)


def _owned_paths(data_dir: Path, state_dir: Path) -> Iterator[Path]:
    for pattern in _OWNED_STATE:
        yield from state_dir.glob(pattern)
    for path in (state_dir / "state").glob("*"):
        # Next to the database: its older copies, and where the cron plugin remembers whose jobs it
        # reports. Without that the plugin asks the cloud for the new owner's.
        if path.name not in {_STATE_DB, f"{_STATE_DB}-wal", f"{_STATE_DB}-shm", f"{_STATE_DB}.seal"}:
            yield path
    yield ManifestStorage(data_dir).manifest_path
    yield data_dir / COPIES_FILE_NAME
    # The owner's own AI plan, with its sign-in; Claude Code itself (300 MB) stays installed.
    for path in subscription_dir(data_dir).glob("*"):
        if path not in (claude_home(data_dir), claude_config_dir(data_dir)):
            yield path
    yield from claude_config_dir(data_dir).glob("*")


def _remove(path: Path) -> None:
    for attempt in range(1, _REMOVE_ATTEMPTS + 1):
        try:
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path)
            else:
                path.unlink(missing_ok=True)
            return
        except OSError:
            if attempt == _REMOVE_ATTEMPTS:
                raise
            time.sleep(_REMOVE_PAUSE_S)


def _empty_state_db(path: Path) -> None:
    if not path.is_file():
        return
    with contextlib.closing(sqlite3.connect(path, timeout=_SQLITE_TIMEOUT_S)) as db, db:
        db.execute("PRAGMA secure_delete = ON")
        tables = [
            name
            for (name,) in db.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
            )
        ]
        for table in tables:
            if table == "config_machine_state":
                marks = ", ".join("?" for _ in _INSTALLATION_KEYS)
                db.execute(f"DELETE FROM {table} WHERE state_key NOT IN ({marks})", _INSTALLATION_KEYS)  # noqa: S608
            elif table not in _INSTALLATION_TABLES:
                db.execute(f'DELETE FROM "{table}"')  # noqa: S608
