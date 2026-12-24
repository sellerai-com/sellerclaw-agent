"""``connect chatgpt --events``: the ChatGPT sign-in for the SellerClaw desktop program.

The same steps as ``connect chatgpt`` in a terminal, told as JSON lines on stdout:
``{"event": "code", "code": …, "url": …}``, then ``{"event": "connected"}`` or
``{"event": "failed", "error": …}``. The program takes the sign-in back by writing to stdin or
closing it, by closing stdout, or with SIGTERM: a container engine lets a command run on when the
program that started it is gone.
"""

from __future__ import annotations

import asyncio
import contextlib
import json
import os
import signal
import stat
import sys
import time
from collections.abc import Awaitable, Callable
from typing import Any, Final

import httpx

from sellerclaw_agent.http_clients import async_client
from sellerclaw_agent.subscription import chatgpt_device_login
from sellerclaw_agent.subscription.chatgpt_device_login import OnCode, SignInFailedError

#: As long as ``connect chatgpt`` waits (``cli_subscription.AGENT_START_WAIT_S``).
_AGENT_START_WAIT_S: Final = 120.0
_AGENT_START_POLL_S: Final = 3.0
_PREPARE_TIMEOUT_S: Final = 180.0
_ACTIVATE_TIMEOUT_S: Final = 300.0
_CANCEL_TIMEOUT_S: Final = 30.0

_CANCELLED: Final = "The sign-in was cancelled."
_NO_ANSWER: Final = "The agent did not answer."

Emit = Callable[[dict[str, str]], None]
SignIn = Callable[[OnCode], Awaitable[None]]


def run(base_url: str, headers: dict[str, str]) -> int:
    events = sys.stdout.fileno()

    def emit(event: dict[str, str]) -> None:
        os.write(events, (json.dumps(event) + "\n").encode())

    # Only events go to stdout; whatever else would print there does not.
    with contextlib.redirect_stdout(sys.stderr):
        return asyncio.run(_until_cancelled(emit, base_url, headers, stdin=sys.stdin.fileno(), stdout=events))


async def _until_cancelled(emit: Emit, base_url: str, headers: dict[str, str], *, stdin: int, stdout: int) -> int:
    async def connected() -> None:
        async with async_client(base_url=base_url, headers=headers) as agent:
            await connect(emit, agent)

    work = asyncio.create_task(connected())
    loop = asyncio.get_running_loop()

    def cancel() -> None:
        # Once: a second cancel would interrupt the clean-up of the first.
        for fd in (stdin, stdout):
            loop.remove_reader(fd)
        for number in _STOP_SIGNALS:
            loop.add_signal_handler(number, lambda: None)
        work.cancel()

    for number in _STOP_SIGNALS:
        loop.add_signal_handler(number, cancel)
    for fd in (stdin, stdout):
        # A pipe held by the program. Stdout becomes "readable" when its other end is closed.
        if _is_pipe(fd):
            loop.add_reader(fd, cancel)
    try:
        await work
    except (asyncio.CancelledError, BrokenPipeError):
        error = _CANCELLED
    except SignInFailedError as exc:
        error = str(exc)
    except httpx.HTTPError:
        error = _NO_ANSWER
    else:
        return 0
    with contextlib.suppress(BrokenPipeError):
        emit({"event": "failed", "error": error})
    return 1


_STOP_SIGNALS: Final = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)


def _is_pipe(fd: int) -> bool:
    mode = os.fstat(fd).st_mode
    return stat.S_ISFIFO(mode) or stat.S_ISSOCK(mode)


async def connect(
    emit: Emit, agent: httpx.AsyncClient, *, sign_in: SignIn = chatgpt_device_login.sign_in
) -> None:
    if not await _agent_comes_up(agent):
        raise SignInFailedError("Your agent is not running.")
    switching = False
    try:
        prepared = await _ask(agent, "/ai-subscription/chatgpt/prepare", _PREPARE_TIMEOUT_S)
        if prepared.get("error"):
            raise SignInFailedError(f"Your agent could not get ready for the sign-in: {prepared['error']}")
        if not prepared.get("ready"):
            raise SignInFailedError("Your agent did not load ChatGPT support in time.")
        await sign_in(lambda code, url: emit({"event": "code", "code": code, "url": url}))
        switching = True
        switched = await _ask(agent, "/ai-subscription/chatgpt/activate", _ACTIVATE_TIMEOUT_S)
    except BaseException as exc:
        # The agent finishes a switch it has begun, with this program or without it.
        if not (switching and isinstance(exc, asyncio.CancelledError)):
            with contextlib.suppress(SignInFailedError, httpx.HTTPError):
                await _ask(agent, "/ai-subscription/chatgpt/cancel", _CANCEL_TIMEOUT_S)
        raise
    if switched.get("error"):
        raise SignInFailedError(f"Your agent could not switch to your ChatGPT plan: {switched['error']}")
    emit({"event": "connected"})


async def _agent_comes_up(agent: httpx.AsyncClient) -> bool:
    """Right after a start OpenClaw still waits for the cloud to configure and start it."""
    deadline = time.monotonic() + _AGENT_START_WAIT_S
    while True:
        with contextlib.suppress(httpx.HTTPError, ValueError):
            health = (await agent.get("/health", timeout=10.0)).json()
            if health["openclaw"]["status"] == "running":
                return True
        if time.monotonic() >= deadline:
            return False
        await asyncio.sleep(_AGENT_START_POLL_S)


async def _ask(agent: httpx.AsyncClient, path: str, timeout: float) -> dict[str, Any]:
    response = await agent.post(path, timeout=timeout)
    try:
        answer = response.json()
    except ValueError:
        answer = None
    if response.is_success and isinstance(answer, dict):
        return answer
    detail = answer.get("detail") if isinstance(answer, dict) else None
    message = detail.get("message") if isinstance(detail, dict) else None
    raise SignInFailedError(message or f"The agent refused ({response.status_code}).")
