"""Whose state a machine holds, and what goes when somebody else signs in on it."""

from __future__ import annotations

import sqlite3
from collections.abc import Callable
from pathlib import Path
from uuid import UUID

import pytest
from sellerclaw_agent.cloud import state_owner
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.state_owner import OWNER_FILE_NAME, StateOwner, forget_owner_state

pytestmark = pytest.mark.unit

_FIRST = UUID("35922ddf-4020-5179-b163-3d90bcb86b00")
_SECOND = UUID("99999999-9999-4999-8999-999999999999")


@pytest.fixture
def sign_in(tmp_path: Path) -> Callable[[UUID], None]:
    def _factory(user_id: UUID) -> None:
        CredentialsStorage(tmp_path).save(
            user_id=user_id,
            user_email="u@example.com",
            user_name="U",
            agent_token="sca_token",
            connected_at="2026-12-24T00:00:00Z",
        )

    return _factory


def test_the_owner_outlives_a_sign_out(tmp_path: Path, sign_in: Callable[[UUID], None]) -> None:
    sign_in(_FIRST)
    StateOwner(tmp_path).remember(_FIRST)
    CredentialsStorage(tmp_path).clear()

    assert StateOwner(tmp_path).load() == _FIRST


def test_the_first_start_with_a_record_takes_whoever_is_signed_in(
    tmp_path: Path, sign_in: Callable[[UUID], None]
) -> None:
    sign_in(_FIRST)

    StateOwner(tmp_path).remember_signed_in()

    assert StateOwner(tmp_path).load() == _FIRST


def test_a_machine_nobody_is_signed_in_on_keeps_its_record(tmp_path: Path) -> None:
    """Also every cloud machine: it is signed in from its environment and has none."""
    StateOwner(tmp_path).remember_signed_in()
    assert not (tmp_path / OWNER_FILE_NAME).exists()

    StateOwner(tmp_path).remember(_FIRST)
    StateOwner(tmp_path).remember_signed_in()
    assert StateOwner(tmp_path).load() == _FIRST


def test_a_record_that_cannot_be_written_does_not_stop_the_start(
    tmp_path: Path, sign_in: Callable[[UUID], None]
) -> None:
    sign_in(_FIRST)
    (tmp_path / OWNER_FILE_NAME).mkdir()

    StateOwner(tmp_path).remember_signed_in()

    assert StateOwner(tmp_path).load() is None


@pytest.mark.parametrize("text", ["", "[]", "{}", '{"user_id": null}', '{"user_id": "42"}'])
def test_an_unreadable_record_names_nobody(tmp_path: Path, text: str) -> None:
    (tmp_path / OWNER_FILE_NAME).write_text(text)

    assert StateOwner(tmp_path).load() is None


# --- what goes --------------------------------------------------------------------------------------

_OWNED = (
    "state/agents/supervisor/agent/openclaw-agent.sqlite",
    "state/agents/supervisor/agent/openclaw-agent.sqlite-wal",
    "state/agents/supervisor/sessions/chat.jsonl",
    "state/workspace-supervisor/MEMORY.md",
    "state/workspace-supervisor/memory/2026-12-24.md",
    "state/credentials/whatsapp/default/creds.json",
    "state/browser/openclaw/user-data/Default/Cookies",
    "state/chrome-profile/Default/Cookies",
    "state/media/inbound/photo.jpg",
    "state/logs/openclaw.log",
    "state/openclaw.json",
    "state/openclaw.json.bak",
    "state/sellerclaw-config-version",
    "state/state/sellerclaw-cron-sync.json",
    "state/state/openclaw.sqlite.pre-startup-1.bak",
    "data/manifest.json",
    "data/state_restored_after_connect.json",
    "data/ai-subscription/state.json",
    "data/ai-subscription/status.json",
    "data/ai-subscription/chatgpt-auth.json",
    "data/ai-subscription/claude/.credentials.json",
    "data/ai-subscription/claude/projects/p/session.jsonl",
)
_KEPT = (
    "state/client/credentials.sqlite",
    "state/config-journal-fingerprint.key",
    "state/extensions/plugin/index.js",
    "state/npm/projects/mem0/package.json",
    "state/state/openclaw.sqlite.seal",
    "state/workspace/AGENTS.md",
    "data/secrets.json",
    "data/cron_standby.json",
    "data/ai-subscription/claude-home/.local/share/claude/versions/2.0.0",
)


@pytest.fixture
def machine(tmp_path: Path) -> Path:
    for name in (*_OWNED, *_KEPT):
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("the first owner's" if name in _OWNED else "the installation's")
    with sqlite3.connect(tmp_path / "state" / "state" / "openclaw.sqlite") as db:
        db.executescript(
            """
            CREATE TABLE schema_meta (meta_key TEXT PRIMARY KEY, schema_version INTEGER);
            CREATE TABLE config_health_entries (config_path TEXT PRIMARY KEY, entry_json TEXT);
            CREATE TABLE config_machine_state (
                state_key TEXT PRIMARY KEY, value_json TEXT NOT NULL, updated_at_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE cron_jobs (job_id TEXT PRIMARY KEY, job_json TEXT);
            CREATE TABLE cron_run_receipts (
                id INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT REFERENCES cron_jobs(job_id)
            );
            INSERT INTO schema_meta VALUES ('primary', 42);
            INSERT INTO config_health_entries VALUES ('openclaw.json', '{}');
            INSERT INTO config_machine_state VALUES
                ('plugins.installedIndex', '{"mem0": true}', 1),
                ('cron.defaultStoreKey', '"jobs"', 1),
                ('config.lastTouchedAt', '"now"', 1),
                ('authProfiles.store', '{"profiles": {"openai:me": {"refresh": "the-first-owners-key"}}}', 1);
            INSERT INTO cron_jobs VALUES ('morning', '{}');
            INSERT INTO cron_run_receipts (job_id) VALUES ('morning');
            """
        )
    db.close()
    return tmp_path


def _rows(db_path: Path, query: str) -> list[tuple[object, ...]]:
    db = sqlite3.connect(db_path)
    try:
        return db.execute(query).fetchall()
    finally:
        db.close()


def test_everything_of_the_first_owner_goes_and_the_installation_stays(machine: Path) -> None:
    forget_owner_state(data_dir=machine / "data", state_dir=machine / "state")

    assert [name for name in _OWNED if (machine / name).exists()] == []
    assert [name for name in _KEPT if not (machine / name).exists()] == []
    db = machine / "state" / "state" / "openclaw.sqlite"
    assert _rows(db, "SELECT state_key FROM config_machine_state ORDER BY 1") == [
        ("config.lastTouchedAt",),
        ("cron.defaultStoreKey",),
        ("plugins.installedIndex",),
    ]
    assert _rows(db, "SELECT schema_version FROM schema_meta") == [(42,)]
    assert _rows(db, "SELECT * FROM cron_jobs") == _rows(db, "SELECT * FROM cron_run_receipts") == []
    assert b"the-first-owners-key" not in db.read_bytes()


def test_an_empty_machine_has_nothing_to_forget(tmp_path: Path) -> None:
    forget_owner_state(data_dir=tmp_path / "data", state_dir=tmp_path / "state")

    assert list(tmp_path.iterdir()) == []


def test_a_link_out_of_the_state_dir_is_removed_and_not_followed(machine: Path) -> None:
    elsewhere = machine / "elsewhere"
    elsewhere.mkdir()
    (elsewhere / "kept.txt").write_text("not ours")
    (machine / "state" / "workspace-linked").symlink_to(elsewhere)

    forget_owner_state(data_dir=machine / "data", state_dir=machine / "state")

    assert not (machine / "state" / "workspace-linked").is_symlink()
    assert (elsewhere / "kept.txt").exists()


def test_a_file_that_cannot_be_removed_is_an_error(machine: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(state_owner, "_REMOVE_PAUSE_S", 0.0)

    def busy(_path: object) -> None:
        raise OSError("Device or resource busy")

    monkeypatch.setattr(state_owner.shutil, "rmtree", busy)

    with pytest.raises(OSError, match="busy"):
        forget_owner_state(data_dir=machine / "data", state_dir=machine / "state")
