from __future__ import annotations

import io
import json
import stat
import tarfile
from collections.abc import Callable
from contextlib import nullcontext
from pathlib import Path
from typing import Any
from unittest.mock import MagicMock

import httpx
import pytest
from httpx import Client as HttpxClient
from sellerclaw_agent.cloud.restore_state import bring_sign_ins, cloud_has_newer, run_restore_if_needed
from sellerclaw_agent.cloud.sign_in_copies import BROWSER, WHATSAPP, SignInCopies
from sellerclaw_agent.cloud.state_backup import build_state_backup_archive
from sellerclaw_agent.cloud.whatsapp_session_backup import build_whatsapp_session_archive

pytestmark = pytest.mark.unit

_BROWSER_PATH = "/agent/connection/state-backup"
_WHATSAPP_PATH = "/agent/connection/whatsapp/session"

Routes = dict[str, httpx.Response]


@pytest.fixture
def cloud(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Callable[[Routes], list[str]]:
    """Point the restore at a fake cloud; returns the list of requested paths."""
    monkeypatch.setenv("OPENCLAW_STATE_DIR", str(tmp_path))
    monkeypatch.setenv("AGENT_API_KEY", "secret-token")
    monkeypatch.setenv("SELLERCLAW_API_URL", "http://example.com")
    monkeypatch.setenv("SELLERCLAW_DATA_DIR", str(tmp_path / "data"))
    monkeypatch.setattr("sellerclaw_agent.cloud.restore_state.RETRY_PAUSES_S", (0.0, 0.0))
    (tmp_path / "data").mkdir()

    def install(routes: Routes) -> list[str]:
        requested: list[str] = []

        def handler(request: httpx.Request) -> httpx.Response:
            assert request.headers.get("authorization") == "Bearer secret-token"
            requested.append(request.url.path)
            return routes.get(request.url.path, httpx.Response(404))

        def _client_factory(**kwargs: Any) -> httpx.Client:
            kwargs.pop("transport", None)
            return HttpxClient(transport=httpx.MockTransport(handler), **kwargs)

        monkeypatch.setattr("sellerclaw_agent.cloud.restore_state.httpx.Client", _client_factory)
        return requested

    return install


def _browser_archive(tmp_path: Path, *, cookies: str = "jar") -> bytes:
    src = tmp_path / f"upstream-browser-{cookies}"
    (src / "browser" / "openclaw" / "user-data" / "Default").mkdir(parents=True)
    (src / "browser" / "openclaw" / "user-data" / "Default" / "Cookies").write_text(cookies, encoding="utf-8")
    archive = build_state_backup_archive(src)
    assert archive is not None
    return archive


def _whatsapp_archive(tmp_path: Path, *, phone: str = "15550001111") -> bytes:
    src = tmp_path / f"upstream-whatsapp-{phone}"
    account = src / "credentials" / "whatsapp" / "default"
    account.mkdir(parents=True)
    (account / "creds.json").write_text(json.dumps({"me": {"id": f"{phone}:1@s.whatsapp.net"}}))
    (account / "session-15550002222.0.json").write_text("{}")
    archive = build_whatsapp_session_archive(src)
    assert archive is not None
    return archive


def _browser_cookies(tmp_path: Path) -> Path:
    return tmp_path / "browser" / "openclaw" / "user-data" / "Default" / "Cookies"


def _whatsapp_creds(tmp_path: Path) -> Path:
    return tmp_path / "credentials" / "whatsapp" / "default" / "creds.json"


def test_run_restore_skips_without_agent_api_key(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OPENCLAW_STATE_DIR", str(tmp_path))
    monkeypatch.delenv("AGENT_API_KEY", raising=False)
    client_ctor = MagicMock()
    monkeypatch.setattr("sellerclaw_agent.cloud.restore_state.httpx.Client", client_ctor)
    run_restore_if_needed()
    client_ctor.assert_not_called()


def test_run_restore_restores_both_categories_on_an_empty_machine(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    requested = cloud(
        {
            _BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path)),
            _WHATSAPP_PATH: httpx.Response(200, content=_whatsapp_archive(tmp_path)),
        }
    )
    run_restore_if_needed()
    assert requested == [_WHATSAPP_PATH, _BROWSER_PATH]
    assert _browser_cookies(tmp_path).read_text() == "jar"
    creds = _whatsapp_creds(tmp_path)
    assert json.loads(creds.read_text()) == {"me": {"id": "15550001111:1@s.whatsapp.net"}}
    # Credentials come back private, like Baileys writes them.
    assert stat.S_IMODE(creds.stat().st_mode) == 0o600
    assert stat.S_IMODE(creds.parent.stat().st_mode) == 0o700
    assert (creds.parent / "session-15550002222.0.json").read_text() == "{}"


def test_run_restore_keeps_local_browser_logins_but_still_restores_whatsapp(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    """A profile on disk is newer than any backup and wins — that says nothing about WhatsApp."""
    cookies = _browser_cookies(tmp_path)
    cookies.parent.mkdir(parents=True)
    cookies.write_text("local", encoding="utf-8")
    requested = cloud({_WHATSAPP_PATH: httpx.Response(200, content=_whatsapp_archive(tmp_path))})
    run_restore_if_needed()
    assert requested == [_WHATSAPP_PATH]
    assert cookies.read_text() == "local"
    assert _whatsapp_creds(tmp_path).is_file()


def test_run_restore_keeps_a_local_whatsapp_session(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    creds = _whatsapp_creds(tmp_path)
    creds.parent.mkdir(parents=True)
    creds.write_text('{"me": "local"}', encoding="utf-8")
    requested = cloud({_BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path))})
    run_restore_if_needed()
    assert requested == [_BROWSER_PATH]
    assert creds.read_text() == '{"me": "local"}'
    assert _browser_cookies(tmp_path).read_text() == "jar"


def test_run_restore_after_clean_start_restores_only_whatsapp(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    cloud: Callable[[Routes], list[str]],
) -> None:
    """clean=True wipes sessions and memory; the WhatsApp link is identity, not memory."""
    monkeypatch.setenv("RESET_STATE", "1")
    requested = cloud(
        {
            _BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path)),
            _WHATSAPP_PATH: httpx.Response(200, content=_whatsapp_archive(tmp_path)),
        }
    )
    run_restore_if_needed()
    assert requested == [_WHATSAPP_PATH]
    assert _whatsapp_creds(tmp_path).is_file()
    assert not _browser_cookies(tmp_path).exists()


def test_run_restore_downloads_browser_backup_when_only_chats_exist(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    """Sessions on disk say nothing about browser logins — the restore must still run."""
    store = tmp_path / "agents" / "a" / "agent" / "openclaw-agent.sqlite"
    store.parent.mkdir(parents=True)
    store.write_bytes(b"SQLite format 3\x00")
    cloud({_BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path))})
    run_restore_if_needed()
    assert _browser_cookies(tmp_path).read_text() == "jar"


def test_run_restore_noop_on_404(tmp_path: Path, cloud: Callable[[Routes], list[str]]) -> None:
    requested = cloud({})
    run_restore_if_needed()
    assert requested == [_WHATSAPP_PATH, _BROWSER_PATH]
    assert not (tmp_path / "browser").exists()
    assert not (tmp_path / "chrome-profile").exists()
    assert not (tmp_path / "credentials").exists()


@pytest.mark.parametrize(
    "whatsapp_response",
    [
        pytest.param(httpx.Response(500), id="cloud-error"),
        pytest.param(httpx.Response(200, content=b"not a tarball"), id="garbage"),
    ],
)
def test_run_restore_browser_survives_a_failed_whatsapp_restore(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
    whatsapp_response: httpx.Response,
) -> None:
    cloud(
        {
            _BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path)),
            _WHATSAPP_PATH: whatsapp_response,
        }
    )
    run_restore_if_needed()
    assert _browser_cookies(tmp_path).read_text() == "jar"
    assert not _whatsapp_creds(tmp_path).exists()


def test_run_restore_refuses_a_whatsapp_archive_escaping_its_directory(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tf:
        raw = b"{}"
        info = tarfile.TarInfo(name="openclaw.json")
        info.size = len(raw)
        tf.addfile(info, io.BytesIO(raw))
    cloud({_WHATSAPP_PATH: httpx.Response(200, content=buffer.getvalue())})
    run_restore_if_needed()
    assert not (tmp_path / "openclaw.json").exists()


def test_run_restore_does_not_plant_a_legacy_session_store(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
) -> None:
    """A cold start against a pre-2026-08-20 archive must not resurrect OpenClaw sessions.

    Such an archive holds nothing but sessions, and unpacking them made the gateway refuse to
    start ("Legacy session store requires migration") on every boot of a freshly built machine.
    """
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tf:
        for name, raw in (
            ("agents/supervisor/sessions/sessions.json", b"{}"),
            ("agents/supervisor/sessions/6aaf.jsonl", b'{"role":"user"}\n'),
        ):
            info = tarfile.TarInfo(name=name)
            info.size = len(raw)
            tf.addfile(info, io.BytesIO(raw))
    cloud({_BROWSER_PATH: httpx.Response(200, content=buffer.getvalue())})
    run_restore_if_needed()

    assert not (tmp_path / "agents").exists()


# --- what the first connect of a new sign-in does -------------------------------------------------


@pytest.fixture
def copies(tmp_path: Path) -> SignInCopies:
    return SignInCopies(tmp_path / "data")


@pytest.fixture
def left_here(tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies) -> dict[str, bytes]:
    """The machine as the agent left it for another one: its files, and the copies it sent last."""
    cookies, creds = _browser_cookies(tmp_path), _whatsapp_creds(tmp_path)
    for path, text in ((cookies, "before the move"), (creds, '{"me": "before the move"}')):
        path.parent.mkdir(parents=True)
        path.write_text(text, encoding="utf-8")
    leveldb = cookies.parent / "Local Storage" / "leveldb"
    leveldb.mkdir(parents=True)
    (leveldb / "000003.log").write_text("before the move")
    sent = {
        _BROWSER_PATH: _browser_archive(tmp_path, cookies="sent-before-the-move"),
        _WHATSAPP_PATH: _whatsapp_archive(tmp_path, phone="1"),
    }
    copies.remember(BROWSER, sent[_BROWSER_PATH])
    copies.remember(WHATSAPP, sent[_WHATSAPP_PATH])
    return sent


def _bring(tmp_path: Path, copies: SignInCopies) -> bool:
    return bring_sign_ins(
        "secret-token", state_dir=tmp_path, copies=copies, may_write=lambda _replacing: nullcontext(True)
    )


def test_sign_ins_made_on_another_machine_since_replace_the_ones_here(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, left_here: dict[str, bytes]
) -> None:
    _ = left_here
    cloud(
        {
            _BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path, cookies="made in the cloud")),
            _WHATSAPP_PATH: httpx.Response(200, content=_whatsapp_archive(tmp_path, phone="2")),
        }
    )
    assert cloud_has_newer("secret-token", copies)

    assert _bring(tmp_path, copies)

    cookies = _browser_cookies(tmp_path)
    assert cookies.read_text() == "made in the cloud"
    assert not (cookies.parent / "Local Storage").exists(), "an old log would be replayed into the new profile"
    assert json.loads(_whatsapp_creds(tmp_path).read_text()) == {"me": {"id": "2:1@s.whatsapp.net"}}
    assert not cloud_has_newer("secret-token", copies)
    assert [path.name for path in tmp_path.glob(".*")] == [], "nothing is left of the swap"


@pytest.mark.parametrize("in_the_cloud", ["the-copy-sent-from-here", "nothing"])
def test_sign_ins_here_stay_when_no_other_machine_wrote_a_copy(
    tmp_path: Path,
    cloud: Callable[[Routes], list[str]],
    copies: SignInCopies,
    left_here: dict[str, bytes],
    in_the_cloud: str,
) -> None:
    """They may be newer than the copy: signed in to since it was sent."""
    cloud(
        {path: httpx.Response(200, content=copy) for path, copy in left_here.items()}
        if in_the_cloud != "nothing"
        else {}
    )
    assert not cloud_has_newer("secret-token", copies)

    assert _bring(tmp_path, copies)

    assert _browser_cookies(tmp_path).read_text() == "before the move"
    assert json.loads(_whatsapp_creds(tmp_path).read_text()) == {"me": "before the move"}


def test_sign_ins_of_a_machine_without_a_record_stay_and_nothing_is_downloaded(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], left_here: dict[str, bytes]
) -> None:
    """An agent updated from a version that kept none."""
    requested = cloud({path: httpx.Response(200, content=copy) for path, copy in left_here.items()})
    no_record = SignInCopies(tmp_path)

    assert _bring(tmp_path, no_record)
    assert not cloud_has_newer("secret-token", no_record)

    assert requested == []
    assert _browser_cookies(tmp_path).read_text() == "before the move"


def test_a_copy_without_browser_sign_ins_replaces_nothing(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, left_here: dict[str, bytes]
) -> None:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as tf:
        tf.addfile(tarfile.TarInfo(name="agents/supervisor/sessions/sessions.json"), io.BytesIO(b""))
    cloud({**{path: httpx.Response(200, content=copy) for path, copy in left_here.items()},
           _BROWSER_PATH: httpx.Response(200, content=buffer.getvalue())})

    assert _bring(tmp_path, copies)

    assert _browser_cookies(tmp_path).read_text() == "before the move"


def test_whatsapp_linked_elsewhere_reaches_a_machine_that_once_found_no_copy(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    routes: Routes = {}
    cloud(routes)
    assert _bring(tmp_path, copies)
    creds = _whatsapp_creds(tmp_path)
    creds.parent.mkdir(parents=True)
    creds.write_text('{"me": "linked here, never sent"}')
    routes[_WHATSAPP_PATH] = httpx.Response(200, content=_whatsapp_archive(tmp_path, phone="2"))

    assert _bring(tmp_path, copies)

    assert json.loads(creds.read_text()) == {"me": {"id": "2:1@s.whatsapp.net"}}


def test_a_refused_write_leaves_the_files_and_is_not_settled(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, left_here: dict[str, bytes]
) -> None:
    cloud(
        {
            _BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path, cookies="made in the cloud")),
            _WHATSAPP_PATH: httpx.Response(200, content=left_here[_WHATSAPP_PATH]),
        }
    )
    asked: list[bool] = []

    def may_write(replacing: bool) -> nullcontext[bool]:
        asked.append(replacing)
        return nullcontext(False)

    assert not bring_sign_ins("secret-token", state_dir=tmp_path, copies=copies, may_write=may_write)

    assert asked == [True]
    assert _browser_cookies(tmp_path).read_text() == "before the move"
    assert cloud_has_newer("secret-token", copies), "still to be taken"


def test_a_machine_that_started_empty_need_not_ask_again_on_its_first_connect(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    """Every start of a cloud machine: OpenClaw's start waits for no second download."""
    cloud({_BROWSER_PATH: httpx.Response(200, content=_browser_archive(tmp_path))})

    run_restore_if_needed()

    assert copies.compared_for("secret-token")


@pytest.mark.parametrize("reason", ["files-on-disk", "cloud-error"])
def test_the_first_connect_asks_when_the_container_start_could_not_tell(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, reason: str
) -> None:
    if reason == "files-on-disk":
        cookies = _browser_cookies(tmp_path)
        cookies.parent.mkdir(parents=True)
        cookies.write_text("local")
        cloud({})
    else:
        cloud({_BROWSER_PATH: httpx.Response(503)})

    run_restore_if_needed()

    assert not copies.compared_for("secret-token")


def test_a_download_that_failed_keeps_the_only_sign_ins_from_being_replaced(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    """The browser starts all the same and leaves a fresh, empty profile here."""
    routes: Routes = {_BROWSER_PATH: httpx.Response(503)}
    requested = cloud(routes)
    assert not _bring(tmp_path, copies)
    assert requested.count(_BROWSER_PATH) == 3, "asked again before giving up"
    cookies = _browser_cookies(tmp_path)
    cookies.parent.mkdir(parents=True)
    cookies.write_text("fresh and empty")

    routes[_BROWSER_PATH] = httpx.Response(200, content=_browser_archive(tmp_path, cookies="the only sign-ins"))

    assert cloud_has_newer("secret-token", copies), "nothing goes up from here"
    assert _bring(tmp_path, copies), "taken at the next start"
    assert cookies.read_text() == "the only sign-ins"
    assert not cloud_has_newer("secret-token", copies)


def test_a_new_container_started_offline_asks_again_on_its_first_connect(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    """An update replaces the container, and with it the sign-ins: the disk that stays says that the
    cloud's copies were looked at, and that was before."""
    sign_ins = _browser_archive(tmp_path)
    copies.remember(BROWSER, sign_ins)
    copies.remember(WHATSAPP, None)
    copies.mark_compared("secret-token")
    assert copies.compared_for("secret-token")

    cloud({path: httpx.Response(503) for path in (_BROWSER_PATH, _WHATSAPP_PATH)})
    run_restore_if_needed()
    assert not copies.compared_for("secret-token")

    cloud({_BROWSER_PATH: httpx.Response(200, content=sign_ins)})
    assert _bring(tmp_path, copies)
    copies.mark_compared("secret-token")
    assert _browser_cookies(tmp_path).read_text() == "jar"
    assert copies.compared_for("secret-token")


def test_a_clean_start_does_not_ask_for_the_browser_again_and_again(
    cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    cloud({})
    copies.owe(BROWSER)
    copies.mark_compared("secret-token")
    assert copies.compared_for("secret-token")


def test_a_failed_download_holds_nothing_back_when_the_cloud_has_no_copy(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies
) -> None:
    routes: Routes = {_BROWSER_PATH: httpx.Response(503)}
    cloud(routes)
    assert not _bring(tmp_path, copies)

    del routes[_BROWSER_PATH]

    assert not cloud_has_newer("secret-token", copies)


@pytest.mark.parametrize("status", [401, 403])
def test_a_refusal_is_not_asked_again(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, status: int
) -> None:
    requested = cloud({_BROWSER_PATH: httpx.Response(status)})

    assert not _bring(tmp_path, copies)

    assert requested.count(_BROWSER_PATH) == 1


@pytest.mark.parametrize("damage", ["not-an-archive", "cut-short"])
def test_a_damaged_copy_does_not_hold_this_machine_back(
    tmp_path: Path, cloud: Callable[[Routes], list[str]], copies: SignInCopies, damage: str
) -> None:
    whole = _browser_archive(tmp_path)
    cloud({_BROWSER_PATH: httpx.Response(200, content=b"oops" if damage == "not-an-archive" else whole[:-40])})

    assert _bring(tmp_path, copies)

    assert not cloud_has_newer("secret-token", copies)
