"""Takes the program without its window through a whole life, with a real engine and a real agent:
install, sign in, leave the agent in the cloud, move it here, download, work, stop, start, quit, start
again, lose the agent to the cloud and bring it back, remove.

    python3 run.py --program ../target/debug/sellerclaw-desktop-check

The cloud is `fake_cloud.py`. Everything carries a name and a folder of its own, so a real agent on
the same computer is never met. Exit code 0: every step was seen both in the program and in the cloud.
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from fake_cloud import Cloud, running

NAME = "scdesk-e2e"
IMAGE = "ghcr.io/sellerai-com/sellerclaw-agent:latest"
MINUTE = 60.0
#: The agent knocks again and again while the cloud machine says goodbye.
GOODBYE_S = 20.0

#: Screens with nothing more to wait for.
DEAD_ENDS = {
    "account",
    "applications",
    "denied",
    "disk",
    "expired",
    "failed",
    "memory",
    "movefail",
    "old",
    "processor",
    "restart",
    "virt",
}
#: The agent is connected and has nothing to do: this cloud never tells it to start.
CONNECTED = {"blocked", "home", "starting"}

began = time.monotonic()


def say(text: str) -> None:
    print(f"{time.monotonic() - began:7.1f}  {text}", flush=True)


class Failed(Exception):
    pass


class Program:
    """The program as a process: views come out, actions go in."""

    def __init__(self, path: Path, env: dict[str, str], log: Path) -> None:
        self.log = log.open("ab")
        self.process = subprocess.Popen(
            [str(path)], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log
        )
        self.views: queue.Queue[dict[str, Any] | None] = queue.Queue()
        self.view: dict[str, Any] = {"screen": "looking"}
        self.seen: set[str] = set()
        self.said = ""
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self) -> None:
        assert self.process.stdout is not None
        for line in self.process.stdout:
            self.views.put(json.loads(line))
        self.views.put(None)

    def press(self, action: str, **fields: Any) -> None:
        assert self.process.stdin is not None
        say(f"  press {action}")
        self.process.stdin.write(json.dumps({"action": action, **fields}).encode() + b"\n")
        self.process.stdin.flush()

    def wait(self, what: str, limit_s: float, done: Callable[[dict[str, Any]], bool]) -> dict[str, Any]:
        """Until `done` likes the view; it is asked every second, because the cloud changes too."""
        until = time.monotonic() + limit_s
        while True:
            self._tell()
            if done(self.view):
                return self.view
            if self.view["screen"] in DEAD_ENDS:
                self._report()
                raise Failed(f"{what}: the program stands on {self.view}")
            if time.monotonic() > until:
                raise Failed(f"{what}: not within {limit_s:.0f} s, the program stands on {self.view}")
            try:
                view = self.views.get(timeout=1)
            except queue.Empty:
                continue
            if view is None:
                raise Failed(f"{what}: the program ended with code {self.process.wait()}")
            self.view = view
            self.seen.add(view["screen"])

    def screen(self, name: str, limit_s: float) -> dict[str, Any]:
        return self.wait(f"screen {name}", limit_s, lambda view: view["screen"] == name)

    def _tell(self) -> None:
        """A line for every new screen, and for every tenth of the download."""
        view = {key: value for key, value in self.view.items() if key not in {"os", "version"}}
        step = str(view if "percent" not in view else (view["phase"], view["percent"] // 10))
        if step != self.said:
            self.said = step
            say(f"  screen {json.dumps(view)}")

    def _report(self) -> None:
        """The program's own support report says more than its screen."""
        if self.view["screen"] != "failed":
            return
        self.press("send_report")
        until = time.monotonic() + 30
        while time.monotonic() < until and self.view.get("report") not in {"sent", "not_sent"}:
            try:
                self.view = self.views.get(timeout=1) or {"screen": "failed", "report": "not_sent"}
            except queue.Empty:
                pass

    def quit(self, limit_s: float) -> None:
        self.press("quit")
        try:
            code = self.process.wait(limit_s)
        except subprocess.TimeoutExpired:
            raise Failed(f"quit: the program still runs after {limit_s:.0f} s") from None
        if code != 0:
            raise Failed(f"quit: the program ended with code {code}")

    def end(self) -> None:
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()
        self.log.close()


class Life:
    """The steps, in their order."""

    def __init__(self, options: argparse.Namespace, cloud: Cloud, port: int) -> None:
        self.options = options
        self.cloud = cloud
        self.home = options.work / "home"
        self.opened = options.work / "bin" / "opened.txt"
        #: What `podman` calls the agent's image, whatever names it loses.
        self.image = ""
        self.times: list[tuple[str, float]] = []
        web = f"http://127.0.0.1:{port}"
        self.env = os.environ | {
            "SELLERCLAW_API_URL": web,
            "SELLERCLAW_WEB_URL": web,
            "SELLERCLAW_AGENT_API_URL": f"http://{options.agent_reaches}:{port}",
            "SELLERCLAW_IMAGE": options.image,
            "SELLERCLAW_DESKTOP_NAME": NAME,
            "SELLERCLAW_DESKTOP_HOME": str(self.home),
        }
        if options.resources:
            self.env["SELLERCLAW_DESKTOP_RESOURCES"] = str(options.resources.resolve())
        if sys.platform == "linux":
            # The file that starts the program with the desktop stays out of the real folder, and the
            # sign-in page is written down instead of opened.
            tools = options.work / "bin"
            tools.mkdir()
            browser = tools / "xdg-open"
            browser.write_text(f'#!/bin/sh\nprintf "%s\\n" "$1" >> "{self.opened}"\n')
            browser.chmod(0o755)
            self.env |= {
                "XDG_CONFIG_HOME": str(options.work / "config"),
                "PATH": f"{tools}{os.pathsep}{os.environ['PATH']}",
            }
        self.program = self._start()

    def _start(self) -> Program:
        return Program(self.options.program, self.env, self.options.work / "program.log")

    def run(self) -> None:
        for step in (
            self.install,
            self.sign_in,
            self.stay_in_cloud,
            self.move_here,
            self.download,
            self.connected,
            self.stop,
            self.start,
            self.quit,
            self.start_again,
            self.away_and_back,
            self.remove,
        ):
            name = step.__name__.replace("_", " ")
            say(name)
            at = time.monotonic()
            step()
            self.times.append((name, time.monotonic() - at))

    # ---- the steps ----

    def install(self) -> None:
        self.program.screen("welcome", MINUTE)
        self.program.press("next")

    def sign_in(self) -> None:
        self._code()
        self.program.screen("cloud", MINUTE)
        if sys.platform == "linux" and "&from=desktop" not in self._opened():
            raise Failed(f"the sign-in page was not opened: {self._opened()!r}")

    def _code(self) -> None:
        # Windows may ask for permission first; on a CI machine nobody has to be asked.
        view = self.program.wait(
            "sign-in",
            5 * MINUTE,
            lambda view: view["screen"] == "permission" or bool(view.get("code")),
        )
        if view["screen"] == "permission":
            self.program.press("next")
            self.program.wait("sign-in", 10 * MINUTE, lambda view: bool(view.get("code")))

    def stay_in_cloud(self) -> None:
        self.program.press("stay_in_cloud")
        self.program.screen("standby", MINUTE)
        self.program.quit(MINUTE)
        self.program.end()
        self.program = self._start()
        self.program.screen("standby", MINUTE)
        if self.cloud.place != "cloud" or self.cloud.knocks:
            raise Failed(f"the agent was to stay in the cloud, and it is {self.cloud.place}")

    def move_here(self) -> None:
        self.program.press("move_here")
        self.program.screen("installing", MINUTE)

    def download(self) -> None:
        phases = set()

        def started(view: dict[str, Any]) -> bool:
            if view["screen"] == "download":
                # The program would try again by itself, in a minute.
                self.program.press("next")
                self.program.view = {"screen": "looking"}
            if view["screen"] == "installing":
                phases.add(view["phase"])
            return "start" in phases

        self.program.wait("the agent's container", self.options.download_minutes * MINUTE, started)

    def connected(self) -> None:
        self._moves_in()
        assert self.cloud.session is not None
        say(f"  agent {self.cloud.session.agent_version} on the {self.cloud.session.runs_on}")
        # The program finds out by itself why a connected agent stays idle.
        view = self.program.screen("blocked", 3 * MINUTE)
        if view["reason"] != "stopped":
            raise Failed(f"an idle agent, and the reason is {view}")
        if sys.platform == "linux":
            self.image = said(["podman", "inspect", "--type=container", "--format={{.Image}}", NAME])[0]

    def stop(self) -> None:
        goodbyes = self.cloud.goodbyes
        self.program.press("stop")
        self.program.screen("stopped", 3 * MINUTE)
        self._said_goodbye(goodbyes)

    def start(self) -> None:
        self.program.press("start")
        self._works(8 * MINUTE)

    def quit(self) -> None:
        goodbyes = self.cloud.goodbyes
        self.program.quit(3 * MINUTE)
        self.program.end()
        self._said_goodbye(goodbyes)

    def start_again(self) -> None:
        self.program = self._start()
        self.program.wait("a second start", MINUTE, lambda view: view["screen"] != "looking")
        if self.program.view["screen"] != "starting":
            raise Failed(f"a second start began with {self.program.view}")
        self._works(8 * MINUTE)

    def away_and_back(self) -> None:
        """The owner moves the agent to the cloud on the website, and here again in the program."""
        signed_out = self.cloud.signed_out
        self.cloud.take_back()
        self.program.screen("signed_out", 5 * MINUTE)
        if self.cloud.signed_out == signed_out:
            raise Failed("the agent left without signing out")
        self.program.press("next")
        self._code()
        self.program.screen("cloud", MINUTE)
        self.program.press("move_here")
        self._moves_in()

    def remove(self) -> None:
        signed_out = self.cloud.signed_out
        self.program.press("ask_remove")
        self.program.wait("the freed space", MINUTE, lambda view: bool(view.get("freed_bytes")))
        self.program.press("remove")
        # Longer than the program gives its engine: then the program itself says what went wrong.
        self.program.screen("removed", 7 * MINUTE)
        self.program.quit(MINUTE)
        if self.cloud.session is not None or self.cloud.signed_out == signed_out:
            raise Failed("the removed agent did not sign out")
        if left := self._left():
            raise Failed(f"left behind: {', '.join(left)}")
        self.program.end()
        self.program = self._start()
        self.program.screen("welcome", MINUTE)
        self.program.quit(MINUTE)

    # ---- what they look at ----

    def _moves_in(self) -> None:
        """The first knock hands the agent over, and the last one is let in after the goodbye."""
        self.cloud.knocks.clear()
        self.program.seen.clear()
        self._works(8 * MINUTE)
        knocks = self.cloud.knocks
        say(f"  knocks {knocks}")
        if knocks[0] != "agent_move_in_progress" or knocks[-1] != "connected":
            raise Failed(f"the agent moved in another way: {knocks}")
        if "moving" not in self.program.seen:
            raise Failed(f"the program did not say that the agent is moving, only {self.program.seen}")

    def _works(self, limit_s: float) -> None:
        """The cloud hears the agent, and the program says so."""
        pings = self.cloud.pings
        self.program.wait(
            "the agent's connection",
            limit_s,
            lambda view: view["screen"] in CONNECTED and self.cloud.connected and self.cloud.pings > pings,
        )

    def _said_goodbye(self, before: int) -> None:
        if self.cloud.goodbyes == before:
            raise Failed("the agent was stopped before it could say goodbye to the cloud")

    def _opened(self) -> str:
        return self.opened.read_text() if self.opened.exists() else ""

    def _left(self) -> list[str]:
        """What a removed program should have taken with it."""
        left = [str(path) for path in self.home.glob("*.json")]
        files = [path for path in self.home.rglob("*") if path.is_file() and not path.is_symlink()]
        if (size := sum(path.stat().st_size for path in files)) > 20_000_000:
            left.append(f"{size / 1e6:.0f} MB in {self.home}")
        if sys.platform == "linux":
            left += podman_has(self.image)
            left += [str(path) for path in (self.options.work / "config" / "autostart").glob("*")]
        elif sys.platform == "win32":
            listed = subprocess.run(["wsl.exe", "--list", "--quiet"], capture_output=True, check=False)
            left += [name for name in listed.stdout.decode("utf-16-le", "ignore").split() if name == NAME]
        else:
            for engine in mac_engines(self.home):
                left += [str(engine)] if engine.exists() else []
                left += said(["pgrep", "-fl", str(engine)])
        return left


def said(command: list[str]) -> list[str]:
    done = subprocess.run(command, capture_output=True, text=True, errors="replace", check=False)
    return done.stdout.splitlines() if done.returncode == 0 else []


def podman_has(image: str) -> list[str]:
    here = [
        *said(["podman", "ps", "--all", "--format=container {{.Names}}"]),
        *said(["podman", "volume", "ls", "--format=volume {{.Name}}"]),
    ]
    images = said(["podman", "image", "ls", "--all", "--no-trunc", "--format=image {{.ID}}"])
    return [thing for thing in here if NAME in thing] + [line for line in images if image in line]


def mac_engines(home: Path) -> list[Path]:
    """Where the program keeps its virtual machine: beside its files, or where the path is shorter
    (`core/src/engine/lima/mod.rs`)."""
    return [home / "lima", *Path("/Users/Shared").glob(f".{NAME}-*")]


def sweep(work: Path) -> None:
    """What this run left, or an earlier one that broke off, except the logs. Only things with our own
    name go."""
    if sys.platform == "linux":
        for name in (NAME, f"{NAME}-before-update"):
            said(["podman", "rm", "--force", "--time=5", name])
        said(["podman", "volume", "rm", f"{NAME}-data"])
    elif sys.platform == "win32":
        said(["wsl.exe", "--unregister", NAME])
    else:
        for engine in mac_engines(work / "home"):
            said(["pkill", "-9", "-f", str(engine)])
            shutil.rmtree(engine, ignore_errors=True)
    for name in ("home", "config", "bin"):
        shutil.rmtree(work / name, ignore_errors=True)


def own_address() -> str:
    """This computer as a virtual machine on it sees it. Nothing is sent."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.connect(("192.0.2.1", 9))
        return str(probe.getsockname()[0])


def tail(path: Path, lines: int) -> str:
    return "\n".join(path.read_text(errors="replace").splitlines()[-lines:]) if path.exists() else ""


def summary(life: Life, verdict: str) -> None:
    rows = [f"{name:<14}{seconds:7.1f} s" for name, seconds in life.times]
    text = "\n".join([*rows, verdict])
    print(f"\n{text}", flush=True)
    if page := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(page).open("a", encoding="utf-8") as file:
            file.write(f"```\n{text}\n```\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--program", type=Path, required=True)
    parser.add_argument("--image", default=IMAGE)
    parser.add_argument("--resources", type=Path, help="Windows, macOS: the folder with engine/ in it")
    parser.add_argument("--work", type=Path, help="a folder for the logs and the program's own files")
    parser.add_argument("--download-minutes", type=float, default=30)
    parser.add_argument(
        "--agent-reaches",
        default="host.docker.internal" if sys.platform == "linux" else own_address(),
        help="this computer as the agent in its container reaches it",
    )
    options = parser.parse_args()
    options.program = options.program.resolve()
    options.work = (options.work or Path(tempfile.mkdtemp(prefix="scdesk-"))).resolve()
    options.work.mkdir(parents=True, exist_ok=True)
    requests = (options.work / "cloud.log").open("w", encoding="utf-8")

    def heard(line: str) -> None:
        requests.write(f"{time.monotonic() - began:7.1f}  {line}\n")
        requests.flush()

    sweep(options.work)
    say(f"{options.image}, logs in {options.work}")
    cloud = Cloud(goodbye_s=GOODBYE_S)
    with requests, running(cloud, host="0.0.0.0", tell=heard) as port:
        life = Life(options, cloud, port)
        try:
            life.run()
        except (Failed, KeyboardInterrupt) as error:
            for report in cloud.reports:
                print("== the program's report ==", report.get("error"), report.get("log"), sep="\n")
            print("== the program ==", tail(options.work / "program.log", 80), sep="\n")
            print("== the cloud ==", tail(options.work / "cloud.log", 40), sep="\n")
            # The machine's own words, before the machine goes.
            for log in [log for engine in mac_engines(life.home) for log in engine.glob("*/*.log")]:
                shutil.copy(log, options.work)
            summary(life, f"FAILED: {error}")
            return 1
        finally:
            life.program.end()
            sweep(options.work)
    summary(life, "Everything worked.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
