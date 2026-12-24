"""Browser sign-ins and WhatsApp when the agent comes back to a machine, or first arrives on one."""

from __future__ import annotations

import asyncio
import threading
from collections.abc import Callable
from contextlib import AbstractContextManager
from pathlib import Path
from typing import Any
from uuid import UUID

import pytest
from sellerclaw_agent.cloud.credentials import CredentialsStorage
from sellerclaw_agent.cloud.restore_after_connect import PostConnectRestore
from sellerclaw_agent.cloud.sign_in_copies import BROWSER, COPIES_FILE_NAME, SignInCopies

pytestmark = pytest.mark.unit

_TOKEN = "sca_first_sign_in"
_OTHER_TOKEN = "sca_second_sign_in"


class _Cloud:
    """The restore itself, and what the cloud says about its copies.

    ``gate`` holds the restore until set. ``writes`` are the answers it got to "may I write?".
    """

    def __init__(self) -> None:
        self.restored_for: list[str] = []
        self.compared_for: list[str] = []
        self.settled = True
        self.is_ahead = False
        self.error: Exception | None = None
        self.gate: threading.Event | None = None
        self.replacing = False
        self.writes: list[bool] = []

    def bring(
        self,
        token: str,
        *,
        state_dir: Path,
        copies: SignInCopies,
        may_write: Callable[[bool], AbstractContextManager[bool]],
    ) -> bool:
        _ = state_dir, copies
        self.restored_for.append(token)
        if self.gate is not None:
            self.gate.wait(5)
        if self.error is not None:
            raise self.error
        with may_write(self.replacing) as allowed:
            self.writes.append(allowed)
        return self.settled and allowed

    def has_newer(self, token: str, _copies: SignInCopies) -> bool:
        self.compared_for.append(token)
        if self.error is not None:
            raise self.error
        return self.is_ahead


@pytest.fixture
def cloud() -> _Cloud:
    return _Cloud()


@pytest.fixture
def copies(tmp_path: Path) -> SignInCopies:
    return SignInCopies(tmp_path)


@pytest.fixture
def sign_in(tmp_path: Path) -> Callable[[str], None]:
    def _factory(token: str) -> None:
        CredentialsStorage(tmp_path).save(
            user_id=UUID("35922ddf-4020-5179-b163-3d90bcb86b00"),
            user_email="u@example.com",
            user_name="U",
            agent_token=token,
            connected_at="2026-12-24T00:00:00Z",
        )

    return _factory


@pytest.fixture
def make_post_connect_restore(tmp_path: Path, cloud: _Cloud) -> Callable[[], PostConnectRestore]:
    """Each call is a new agent process over the same data dir."""

    def _factory() -> PostConnectRestore:
        return PostConnectRestore(
            data_dir=tmp_path, state_dir=tmp_path / "state", bring=cloud.bring, cloud_is_ahead=cloud.has_newer
        )

    return _factory


async def test_the_first_connect_restores_and_remembers_it(make_post_connect_restore, cloud, copies, tmp_path) -> None:
    restore = make_post_connect_restore()

    assert restore.maybe_start(token=_TOKEN, openclaw_status="stopped") is True
    assert await restore.wait(timeout_s=2.0) is True

    assert cloud.restored_for == [_TOKEN]
    assert copies.compared_for(_TOKEN)
    assert _TOKEN not in (tmp_path / COPIES_FILE_NAME).read_text(), "the token itself is never written"


async def test_once_per_sign_in_not_on_every_reconnect(make_post_connect_restore, cloud) -> None:
    first = make_post_connect_restore()
    first.maybe_start(token=_TOKEN, openclaw_status="stopped")
    await first.wait(timeout_s=2.0)

    assert first.maybe_start(token=_TOKEN, openclaw_status="stopped") is False
    assert make_post_connect_restore().maybe_start(token=_TOKEN, openclaw_status="stopped") is False
    assert cloud.restored_for == [_TOKEN]


async def test_a_container_that_came_up_without_its_sign_ins_restores_and_overwrites_nothing(
    make_post_connect_restore, cloud, copies, sign_in
) -> None:
    """An update without internet: the sign-in is the same, what it left in the old container is gone."""
    sign_in(_TOKEN)
    copies.mark_compared(_TOKEN)
    copies.owe(BROWSER)
    cloud.is_ahead = True
    send = _Sender()

    assert await make_post_connect_restore().upload(BROWSER, lambda: b"fresh and empty", send) is None
    assert send.sent == []
    assert make_post_connect_restore().maybe_start(token=_TOKEN, openclaw_status="stopped") is True


async def test_a_new_sign_in_asks_again_in_the_same_process(make_post_connect_restore, cloud) -> None:
    """The agent moved to the cloud and came back: nobody restarted this program meanwhile."""
    restore = make_post_connect_restore()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")
    await restore.wait(timeout_s=2.0)

    assert restore.maybe_start(token=_OTHER_TOKEN, openclaw_status="stopped") is True
    await restore.wait(timeout_s=2.0)

    assert cloud.restored_for == [_TOKEN, _OTHER_TOKEN]


async def test_one_restore_at_a_time(make_post_connect_restore, cloud) -> None:
    cloud.gate = threading.Event()
    restore = make_post_connect_restore()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")

    assert restore.maybe_start(token=_TOKEN, openclaw_status="stopped") is False
    cloud.gate.set()
    await restore.wait(timeout_s=2.0)
    assert cloud.restored_for == [_TOKEN]


@pytest.mark.parametrize(
    ("token", "openclaw_status"),
    [
        pytest.param(None, "stopped", id="no-token"),
        pytest.param("", "stopped", id="empty-token"),
        pytest.param(_TOKEN, "running", id="openclaw-running"),
        pytest.param(_TOKEN, "starting", id="openclaw-coming-up"),
    ],
)
async def test_nothing_is_written_under_a_running_agent_or_without_a_sign_in(
    make_post_connect_restore, cloud, copies, token: str | None, openclaw_status: str
) -> None:
    assert make_post_connect_restore().maybe_start(token=token, openclaw_status=openclaw_status) is False

    assert cloud.restored_for == []
    assert not copies.compared_for(_TOKEN), "tried again on a later connect"


@pytest.mark.parametrize("outcome", ["error", "not-settled"])
async def test_an_unfinished_restore_is_tried_again_on_the_next_connect(
    make_post_connect_restore, cloud, copies, outcome: str
) -> None:
    if outcome == "error":
        cloud.error = OSError("cloud unreachable")
    else:
        cloud.settled = False
    restore = make_post_connect_restore()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")
    assert await restore.wait(timeout_s=2.0) is True
    assert not copies.compared_for(_TOKEN)

    assert restore.maybe_start(token=_TOKEN, openclaw_status="stopped") is True
    await restore.wait(timeout_s=2.0)


@pytest.mark.parametrize(
    ("replacing", "written"),
    [
        pytest.param(False, True, id="what-was-missing-still-arrives"),
        pytest.param(True, False, id="files-in-use-stay"),
    ],
)
async def test_start_waits_only_so_long(
    make_post_connect_restore, cloud, copies, replacing: bool, written: bool
) -> None:
    """The cloud expects a command answer within a minute: START goes ahead without the restore, and
    from then on the files on disk are OpenClaw's."""
    cloud.gate = threading.Event()
    cloud.replacing = replacing
    restore = make_post_connect_restore()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")

    assert await restore.wait(timeout_s=0.05) is False

    cloud.gate.set()
    assert await restore.wait(timeout_s=2.0) is True, "the restore itself was not cancelled"
    assert cloud.writes == [written]
    assert copies.compared_for(_TOKEN) is written


async def test_wait_without_a_restore_returns_at_once(make_post_connect_restore) -> None:
    assert await asyncio.wait_for(make_post_connect_restore().wait(timeout_s=30.0), timeout=1.0) is True


async def test_an_abandoned_restore_writes_nothing(make_post_connect_restore, cloud, copies) -> None:
    """Somebody else signed in while the previous owner's sign-ins were still on their way."""
    cloud.gate = threading.Event()
    restore = make_post_connect_restore()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")
    while not cloud.restored_for:
        await asyncio.sleep(0.01)

    restore.abandon()
    assert restore.maybe_start(token=_OTHER_TOKEN, openclaw_status="stopped") is True, "the new owner's own goes"
    cloud.gate.set()
    await restore.wait(timeout_s=2.0)
    while len(cloud.writes) < 2:
        await asyncio.sleep(0.01)

    assert sorted(cloud.writes) == [False, True]
    assert copies.compared_for(_OTHER_TOKEN)


# --- uploads ---------------------------------------------------------------------------------------


class _Sender:
    def __init__(self) -> None:
        self.sent: list[bytes] = []
        self.answer: Any = True

    async def __call__(self, copy: bytes) -> Any:
        self.sent.append(copy)
        return self.answer


async def test_an_ordinary_upload_asks_the_cloud_nothing(make_post_connect_restore, cloud, copies, sign_in) -> None:
    sign_in(_TOKEN)
    copies.mark_compared(_TOKEN)
    send = _Sender()

    assert await make_post_connect_restore().upload(BROWSER, lambda: b"copy", send) == b"copy"

    assert (send.sent, cloud.compared_for) == ([b"copy"], [])
    assert copies.knows(BROWSER)
    assert not copies.is_newer(BROWSER, b"copy")
    assert copies.is_newer(BROWSER, b"written by another machine")


async def test_an_older_copy_never_replaces_a_newer_one(make_post_connect_restore, cloud, sign_in) -> None:
    sign_in(_TOKEN)
    cloud.is_ahead = True
    restore, send = make_post_connect_restore(), _Sender()

    assert await restore.upload(BROWSER, lambda: b"old", send) is None
    assert await restore.upload(BROWSER, lambda: b"old", send) is None

    assert send.sent == []
    assert cloud.compared_for == [_TOKEN], "asked once, not on every attempt"
    # The next connect with OpenClaw stopped takes the newer copy over, and uploads go on.
    assert restore.maybe_start(token=_TOKEN, openclaw_status="stopped") is True
    await restore.wait(timeout_s=2.0)
    assert await restore.upload(BROWSER, lambda: b"new", send) == b"new"


async def test_uploads_go_on_once_the_cloud_has_nothing_newer(
    make_post_connect_restore, cloud, copies, sign_in
) -> None:
    """The same owner signed in anew while OpenClaw runs: no restore, one look."""
    sign_in(_TOKEN)
    restore, send = make_post_connect_restore(), _Sender()

    for copy in (b"one", b"two"):
        assert await restore.upload(BROWSER, lambda copy=copy: copy, send) == copy

    assert cloud.compared_for == [_TOKEN]
    assert copies.compared_for(_TOKEN)


async def test_an_upload_waits_for_a_restore_in_progress(make_post_connect_restore, cloud, sign_in) -> None:
    sign_in(_TOKEN)
    cloud.gate = threading.Event()
    restore, send = make_post_connect_restore(), _Sender()
    restore.maybe_start(token=_TOKEN, openclaw_status="stopped")

    assert await restore.upload(BROWSER, lambda: b"old", send) is None
    cloud.gate.set()
    await restore.wait(timeout_s=2.0)

    assert send.sent == []


async def test_a_failed_look_holds_the_upload_and_is_not_repeated_at_once(
    make_post_connect_restore, cloud, sign_in
) -> None:
    sign_in(_TOKEN)
    cloud.error = OSError("cloud unreachable")
    restore, send = make_post_connect_restore(), _Sender()

    assert await restore.upload(BROWSER, lambda: b"copy", send) is None
    assert await restore.upload(BROWSER, lambda: b"copy", send) is None

    assert (send.sent, cloud.compared_for) == ([], [_TOKEN])


async def test_what_one_account_left_never_goes_to_another_ones_cloud(
    make_post_connect_restore, copies, sign_in
) -> None:
    sign_in(_TOKEN)
    copies.mark_compared(_TOKEN)
    send = _Sender()

    def read_while_somebody_else_signs_in() -> bytes:
        sign_in(_OTHER_TOKEN)
        return b"the first account's"

    assert await make_post_connect_restore().upload(BROWSER, read_while_somebody_else_signs_in, send) is None

    assert send.sent == []


async def test_a_copy_the_cloud_did_not_take_is_not_remembered(make_post_connect_restore, copies, sign_in) -> None:
    sign_in(_TOKEN)
    copies.mark_compared(_TOKEN)
    send = _Sender()
    send.answer = False

    assert await make_post_connect_restore().upload(BROWSER, lambda: b"copy", send) is None

    assert not copies.knows(BROWSER)
