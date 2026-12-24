"""``connect chatgpt --events`` and ``connect claude --sign-in``: what the desktop program runs."""

from __future__ import annotations

import asyncio
import json
import os
import signal
from collections.abc import Callable
from pathlib import Path
from typing import Any

import httpx
import pytest
from rich.console import Console
from sellerclaw_agent import cli, cli_connect_events, cli_subscription
from sellerclaw_agent.subscription import claude_cli
from sellerclaw_agent.subscription.chatgpt_device_login import OnCode, SignInFailedError

pytestmark = pytest.mark.unit

_CODE = {"event": "code", "code": "GR7K-Q2MXA", "url": "https://auth.openai.com/codex/device"}


class _Agent:
    """The local agent API: records what is asked of it; ``answers`` replaces an answer by its path's end."""

    def __init__(self, *, openclaw: str = "running", answers: dict[str, httpx.Response] | None = None) -> None:
        self.openclaw = openclaw
        self.answers = answers or {}
        self.calls: list[str] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        if request.url.path == "/health":
            return httpx.Response(200, json={"openclaw": {"status": self.openclaw}})
        name = request.url.path.rsplit("/", 1)[-1]
        self.calls.append(name)
        default = {"ready": True, "error": None} if name == "prepare" else {"provider": "chatgpt", "error": None}
        return self.answers.get(name) or httpx.Response(200, json=default)


async def _signs_in(on_code: OnCode) -> None:
    on_code(_CODE["code"], _CODE["url"])


async def _connect(agent: _Agent, sign_in: Callable[[OnCode], Any] = _signs_in) -> list[dict[str, str]]:
    events: list[dict[str, str]] = []
    async with httpx.AsyncClient(transport=httpx.MockTransport(agent), base_url="http://agent") as client:
        await cli_connect_events.connect(events.append, client, sign_in=sign_in)
    return events


async def test_a_finished_sign_in_switches_the_agent() -> None:
    agent = _Agent()
    assert await _connect(agent) == [_CODE, {"event": "connected"}]
    assert agent.calls == ["prepare", "activate"]


async def test_a_sign_in_that_failed_is_taken_back() -> None:
    async def fails(on_code: OnCode) -> None:
        raise SignInFailedError("The code expired before it was used.")

    agent = _Agent()
    with pytest.raises(SignInFailedError, match="The code expired"):
        await _connect(agent, fails)
    assert agent.calls == ["prepare", "cancel"]


@pytest.mark.parametrize(
    ("answers", "calls", "reason"),
    [
        pytest.param(
            {"prepare": httpx.Response(200, json={"ready": False, "error": None})},
            ["prepare", "cancel"],
            "did not load ChatGPT support in time",
            id="provider-did-not-load",
        ),
        pytest.param(
            {"prepare": httpx.Response(200, json={"ready": False, "error": "disk full"})},
            ["prepare", "cancel"],
            "could not get ready for the sign-in: disk full",
            id="config-did-not-apply",
        ),
        pytest.param(
            {"activate": httpx.Response(409, json={"detail": {"code": "c", "message": "ChatGPT is not signed in."}})},
            ["prepare", "activate", "cancel"],
            "ChatGPT is not signed in.",
            id="switch-refused",
        ),
        pytest.param(
            {"activate": httpx.Response(200, json={"applied": False, "error": "restart failed"})},
            ["prepare", "activate"],
            "could not switch to your ChatGPT plan: restart failed",
            id="switch-failed",
        ),
        pytest.param(
            {"prepare": httpx.Response(401, json={"detail": "unauthorized"})},
            ["prepare", "cancel"],
            r"The agent refused \(401\)",
            id="refused-without-words",
        ),
    ],
)
async def test_an_agent_that_cannot_follow_says_why(
    answers: dict[str, httpx.Response], calls: list[str], reason: str
) -> None:
    agent = _Agent(answers=answers)
    with pytest.raises(SignInFailedError, match=reason):
        await _connect(agent)
    assert agent.calls == calls


async def test_an_agent_that_does_not_run_cannot_sign_in(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(cli_connect_events, "_AGENT_START_WAIT_S", 0.0)
    agent = _Agent(openclaw="stopped")
    with pytest.raises(SignInFailedError, match="Your agent is not running"):
        await _connect(agent)
    assert agent.calls == []


async def test_a_switch_that_began_is_not_taken_back() -> None:
    """The agent goes on with it when the program leaves."""
    began = asyncio.Event()

    async def slow(request: httpx.Request) -> httpx.Response:
        if request.url.path.endswith("/activate"):
            agent.calls.append("activate")
            began.set()
            await asyncio.Event().wait()
        return agent(request)

    agent = _Agent()
    async with httpx.AsyncClient(transport=httpx.MockTransport(slow), base_url="http://agent") as client:
        task = asyncio.create_task(cli_connect_events.connect(lambda event: None, client, sign_in=_signs_in))
        await began.wait()
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
    assert agent.calls == ["prepare", "activate"]


# --- the program's side of the pipes ---------------------------------------------------------------


class _Pipes:
    def __init__(self) -> None:
        self.stdin, self.to_stdin = os.pipe()
        self.from_stdout, self.stdout = os.pipe()

    def close(self, *fds: int) -> None:
        for fd in fds:
            os.close(fd)

    def events(self) -> list[dict[str, str]]:
        return [json.loads(line) for line in os.read(self.from_stdout, 65536).decode().splitlines()]


async def _run_until(pipes: _Pipes, monkeypatch: pytest.MonkeyPatch, leave: Callable[[], None]) -> tuple[int, bool]:
    """The command as far as the code, then ``leave``; its exit code and whether it cleaned up."""
    cleaned_up = False
    told = asyncio.Event()

    async def connect(emit: cli_connect_events.Emit, agent: httpx.AsyncClient) -> None:
        nonlocal cleaned_up
        emit(_CODE)
        told.set()
        try:
            await asyncio.Event().wait()
        finally:
            await asyncio.sleep(0.05)
            cleaned_up = True

    def emit(event: dict[str, str]) -> None:
        os.write(pipes.stdout, (json.dumps(event) + "\n").encode())

    monkeypatch.setattr(cli_connect_events, "connect", connect)
    command = asyncio.create_task(
        cli_connect_events._until_cancelled(emit, "http://agent", {}, stdin=pipes.stdin, stdout=pipes.stdout)
    )
    await told.wait()
    leave()
    return await asyncio.wait_for(command, 5), cleaned_up


@pytest.mark.parametrize("how", ["a word on stdin", "stdin closed", "SIGTERM", "SIGTERM twice"])
async def test_the_program_takes_the_sign_in_back(monkeypatch: pytest.MonkeyPatch, how: str) -> None:
    pipes = _Pipes()

    def leave() -> None:
        if how == "a word on stdin":
            os.write(pipes.to_stdin, b"cancel\n")
        elif how == "stdin closed":
            os.close(pipes.to_stdin)
        else:
            os.kill(os.getpid(), signal.SIGTERM)
            if how == "SIGTERM twice":
                asyncio.get_running_loop().call_later(0.02, os.kill, os.getpid(), signal.SIGTERM)

    assert await _run_until(pipes, monkeypatch, leave) == (1, True)
    assert pipes.events() == [_CODE, {"event": "failed", "error": "The sign-in was cancelled."}]
    pipes.close(pipes.stdin, pipes.from_stdout, pipes.stdout)


async def test_a_program_that_is_gone_ends_the_sign_in(monkeypatch: pytest.MonkeyPatch) -> None:
    pipes = _Pipes()
    assert await _run_until(pipes, monkeypatch, lambda: os.close(pipes.from_stdout)) == (1, True)
    pipes.close(pipes.stdin, pipes.to_stdin, pipes.stdout)


# --- the flags, and Claude's sign-in -----------------------------------------------------------------


@pytest.fixture()
def console() -> Console:
    return Console(theme=cli._THEME, record=True, width=200)


@pytest.fixture()
def in_container(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> Path:
    monkeypatch.setattr(cli_subscription, "_runs_on_host", lambda: False)
    monkeypatch.setattr(cli_subscription, "_data_dir", lambda: tmp_path)
    return tmp_path


@pytest.mark.parametrize("argv", [["claude", "--events"], ["chatgpt", "--sign-in"], ["claude", "--sign-in", "--events"]])
def test_each_flag_belongs_to_one_plan(in_container: Path, console: Console, argv: list[str]) -> None:
    assert cli_subscription.cmd_connect(console, argv) == 2


def test_the_flags_work_only_in_the_container(monkeypatch: pytest.MonkeyPatch, console: Console) -> None:
    monkeypatch.setattr(cli_subscription, "_runs_on_host", lambda: True)
    assert cli_subscription.cmd_connect(console, ["chatgpt", "--events"]) == 2


class _HandedOver(Exception):
    pass


def _at_a_terminal(monkeypatch: pytest.MonkeyPatch) -> None:
    def become(data_dir: Path) -> None:
        raise _HandedOver(data_dir)

    monkeypatch.setattr(cli_subscription.sys.stdin, "isatty", lambda: True)
    monkeypatch.setattr(cli_subscription.sys.stdout, "isatty", lambda: True)
    monkeypatch.setattr(claude_cli, "exec_login", become)


def test_claude_sign_in_downloads_claude_code_and_hands_over(
    in_container: Path, console: Console, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def install(data_dir: Path, *, on_progress: claude_cli.ProgressCallback) -> None:
        for done in (45_000_000, 45_300_000, 294_000_000):
            on_progress(done, 294_000_000)

    monkeypatch.setattr(claude_cli, "install", install)
    _at_a_terminal(monkeypatch)
    with pytest.raises(_HandedOver):
        cli_subscription.cmd_connect(console, ["claude", "--sign-in"])
    assert capsys.readouterr().out == (
        "Downloading Claude Code…"
        "\rDownloading Claude Code: 45 of 294 MB\033[K"
        "\rDownloading Claude Code: 294 of 294 MB\033[K"
        "\r\033[K"
    )


def test_a_failed_download_is_told_and_nothing_starts(
    in_container: Path, console: Console, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    def install(data_dir: Path, *, on_progress: claude_cli.ProgressCallback) -> None:
        raise claude_cli.ClaudeInstallError("Could not download Claude Code.")

    monkeypatch.setattr(claude_cli, "install", install)
    _at_a_terminal(monkeypatch)
    assert cli_subscription.cmd_connect(console, ["claude", "--sign-in"]) == 1
    assert "Could not download Claude Code." in capsys.readouterr().out


def test_an_installed_claude_code_starts_at_once(
    in_container: Path, console: Console, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(claude_cli, "is_installed", lambda data_dir: True)
    _at_a_terminal(monkeypatch)
    with pytest.raises(_HandedOver):
        cli_subscription.cmd_connect(console, ["claude", "--sign-in"])
    assert capsys.readouterr().out == ""


def test_claude_sign_in_needs_a_terminal(
    in_container: Path, console: Console, monkeypatch: pytest.MonkeyPatch
) -> None:
    _at_a_terminal(monkeypatch)
    monkeypatch.setattr(cli_subscription.sys.stdin, "isatty", lambda: False)
    assert cli_subscription.cmd_connect(console, ["claude", "--sign-in"]) == 1
