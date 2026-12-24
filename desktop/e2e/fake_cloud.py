"""A stand-in for the SellerClaw cloud: what the desktop program and the agent ask of it, and no more.

One owner whose agent runs in the cloud. The sign-in approves itself after the first poll, the agent
moves between the cloud and the computer the way it does in the real cloud (`src/agent/hosting`,
`src/agent/connection` of sellerclaw), and a connected agent never gets a START command, so no model and
no OpenClaw are needed. Standard library only: it runs on every CI machine as it is. By hand:
`python3 fake_cloud.py --port 18080`.
"""

from __future__ import annotations

import argparse
import json
import secrets
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from datetime import UTC, datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any, NamedTuple
from urllib.parse import parse_qs, urlsplit

USER = {
    "id": "7b0c6f3e-0000-4000-8000-000000000001",
    "email": "owner@example.com",
    "name": "Test Owner",
}
#: The agent speaks every ten seconds; the real cloud gives it a minute.
SILENT_AFTER_S = 60.0
HEARTBEAT_S = 15.0


class Answer(NamedTuple):
    status: int
    body: Any = None


def refusal(status: int, code: str, message: str) -> Answer:
    return Answer(status, {"detail": {"code": code, "message": message}})


@dataclass
class Session:
    """The agent as the cloud hears it."""

    id: str
    token: str
    heard_at: float
    openclaw_status: str = "stopped"
    agent_version: str = ""
    runs_on: str = ""


@dataclass
class Cloud:
    """The owner's account. Every method is called under `lock`."""

    web_url: str = ""
    interval_s: int = 1
    #: `not_chosen`, `cloud`, `moving_here` or `computer`, as `GET /agent/hosting/place` names them.
    place: str = "cloud"
    #: The cloud machine while the agent lives there: `provisioning`, `running`, `stopping` or `stopped`.
    machine: str = "running"
    #: The cloud machine saves its work before it hands the agent over: minutes in the real cloud.
    goodbye_s: float = 0.0
    handed_over_at: float | None = None
    lock: threading.RLock = field(default_factory=threading.RLock)
    #: Codes that wait for the owner, with the number of polls so far.
    codes: dict[str, int] = field(default_factory=dict)
    tokens: set[str] = field(default_factory=set)
    session: Session | None = None
    #: For the agent, with the answer to its next ping.
    command: str | None = None
    pings: int = 0
    #: What each try to connect was answered.
    knocks: list[str] = field(default_factory=list)
    goodbyes: int = 0
    signed_out: int = 0
    reports: list[dict[str, Any]] = field(default_factory=list)

    # ---- the public sign-in ----

    def device_code(self) -> Answer:
        device_code = secrets.token_urlsafe(32)
        letters = "BCDFGHJKLMNPQRSTVWXZ"
        user_code = "-".join("".join(secrets.choice(letters) for _ in range(4)) for _ in range(2))
        self.codes[device_code] = 0
        return Answer(
            200,
            {
                "device_code": device_code,
                "user_code": user_code,
                "verification_uri": f"{self.web_url}/auth/device?code={user_code}",
                "expires_in": 900,
                "interval": self.interval_s,
            },
        )

    def device_token(self, body: dict[str, Any]) -> Answer:
        code = body.get("device_code")
        if code not in self.codes:
            return Answer(200, {"error": "invalid_device_code"})
        self.codes[code] += 1
        if self.codes[code] == 1:
            return Answer(200, {"error": "authorization_pending"})
        del self.codes[code]
        token = "sca_" + secrets.token_hex(32)
        self.tokens.add(token)
        return Answer(200, {"agent_token": token, "user": USER})

    # ---- where the agent lives ----

    def where(self) -> Answer:
        # The computer has nothing to do with a machine that is on its way out.
        in_cloud = self.place in {"cloud", "moving_here"}
        return Answer(
            200,
            {
                "place": self.place,
                "cloud_machine": self.machine if in_cloud else None,
                "online": self.online,
                "blocked_by": "stopped" if self.place == "computer" else None,
            },
        )

    def move_here(self) -> Answer:
        if self.place == "computer":
            return Answer(200, {"status": "already_here"})
        if self.place != "not_chosen" and self.machine in {"provisioning", "stopping"}:
            return refusal(409, "hosting_transition_in_flight", "Your cloud machine is busy right now.")
        if self.place == "not_chosen" or self.machine == "stopped":
            self.place = "computer"
            return Answer(200, {"status": "moved"})
        self.place = "moving_here"
        return Answer(200, {"status": "moving"})

    def cancel_move(self) -> Answer:
        """Also a success when there is nothing to take back, or nothing any more."""
        if self.place == "moving_here":
            self.place = "cloud"
        return Answer(204)

    def take_back(self) -> None:
        """The owner moves the agent to the cloud on the website. The computer is told to say goodbye."""
        self.place, self.machine, self.handed_over_at = "cloud", "running", None
        self.command = "disconnect"

    # ---- the agent's connection ----

    @property
    def online(self) -> bool:
        """Somebody works for the owner: the cloud machine or the computer."""
        now = time.monotonic()
        if self.place in {"cloud", "moving_here"} and self.machine == "running":
            return True
        if self.handed_over_at is not None and now - self.handed_over_at < self.goodbye_s:
            return True
        return self.connected

    @property
    def connected(self) -> bool:
        """The cloud hears the agent of the computer."""
        return self.session is not None and time.monotonic() - self.session.heard_at < SILENT_AFTER_S

    def connect(self, token: str, body: dict[str, Any]) -> Answer:
        answer = self._knock(token, body)
        refused = "" if answer.status == 200 else answer.body["detail"]["code"]
        self.knocks.append(refused or "connected")
        return answer

    def _knock(self, token: str, body: dict[str, Any]) -> Answer:
        if self.place in {"cloud", "not_chosen"}:
            return refusal(409, "agent_runs_in_cloud", "Your agent runs in SellerClaw's cloud.")
        if self.place == "moving_here":
            if self.machine in {"provisioning", "stopping"}:
                return refusal(409, "agent_move_in_progress", "Waiting for the cloud machine to settle.")
            # From this knock on the agent lives here, and nothing takes the move back.
            self.place = "computer"
            if self.machine == "running":
                self.handed_over_at = time.monotonic()
                return refusal(409, "agent_move_in_progress", "Your agent is moving to this computer.")
        if self.online:
            return refusal(409, "agent_connection_already_active", "Another agent session is connected.")
        self.session = Session(
            id=str(uuid.uuid4()),
            token=token,
            heard_at=time.monotonic(),
            openclaw_status=str(body.get("openclaw_status") or "stopped"),
            agent_version=str(body.get("agent_version") or ""),
            runs_on=str(body.get("runs_on") or ""),
        )
        return Answer(200, {"agent_instance_id": self.session.id})

    def ping(self, body: dict[str, Any]) -> Answer:
        if self.session is None or body.get("agent_instance_id") != self.session.id:
            return refusal(401, "agent_session_invalidated", "Agent session is no longer valid.")
        self.pings += 1
        self.session.heard_at = time.monotonic()
        self.session.openclaw_status = str(body.get("openclaw_status") or "")
        command, self.command = self.command, None
        if command is None:
            return Answer(200, {"pending_command": None})
        issued = datetime.now(UTC).isoformat()
        order = {"command_id": str(uuid.uuid4()), "command_type": command, "issued_at": issued}
        return Answer(200, {"pending_command": order})

    def disconnect(self, token: str, body: dict[str, Any]) -> Answer:
        if self.session is not None and body.get("agent_instance_id") == self.session.id:
            self.session = None
            self.goodbyes += 1
            if body.get("revoke_tokens", True):
                self.tokens.discard(token)
                self.signed_out += 1
        return Answer(200, {})

    # ---- a report of the program ----

    def report(self, body: dict[str, Any]) -> Answer:
        self.reports.append(body)
        return Answer(201, {"id": str(uuid.uuid4())})


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    #: Set by `running`.
    cloud: Cloud
    tell: Callable[[str], None]
    closing: threading.Event

    def _body(self) -> bytes:
        if self.headers.get("Transfer-Encoding", "").lower() != "chunked":
            return self.rfile.read(int(self.headers.get("Content-Length") or 0))
        pieces = []
        while size := int(self.rfile.readline().split(b";")[0], 16):
            pieces.append(self.rfile.read(size))
            self.rfile.readline()
        self.rfile.readline()
        return b"".join(pieces)

    def _answer(self, answer: Answer) -> None:
        payload = b"" if answer.body is None else json.dumps(answer.body).encode()
        self.send_response(answer.status)
        if answer.status != 204:
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def _route(self, method: str, path: str, token: str, body: bytes) -> Answer | None:
        """`None`: an address the agent may ask about and this cloud has nothing for."""
        cloud = self.cloud

        def fields() -> dict[str, Any]:
            parsed = json.loads(body or b"{}")
            return parsed if isinstance(parsed, dict) else {}

        match method, path:
            case "POST", "/agent/auth/device/code":
                return cloud.device_code()
            case "POST", "/agent/auth/device/token":
                return cloud.device_token(fields())
        if token not in cloud.tokens:
            return Answer(401, {"detail": "Invalid bearer token" if token else "Missing bearer token"})
        match method, path:
            case "GET", "/agent/hosting/place":
                return cloud.where()
            case "POST", "/agent/hosting/move-here":
                return cloud.move_here()
            case "DELETE", "/agent/hosting/move-here":
                return cloud.cancel_move()
            case "POST", "/agent/support-requests/desktop-report":
                return cloud.report(fields())
            case "POST", "/agent/connection/connect":
                return cloud.connect(token, fields())
            case "POST", "/agent/connection/ping":
                return cloud.ping(fields())
            case "POST", "/agent/connection/disconnect":
                return cloud.disconnect(token, fields())
            case "POST" | "DELETE", "/agent/connection/state-backup" | "/agent/connection/whatsapp/session":
                return Answer(204)
        return None

    def _serve(self) -> None:
        url = urlsplit(self.path)
        body = self._body()
        token = self.headers.get("Authorization", "").removeprefix("Bearer ").strip()
        if self.command == "GET" and url.path == "/agent/stream":
            self._stream(token, parse_qs(url.query))
            return
        try:
            with self.cloud.lock:
                answer = self._route(self.command, url.path, token, body)
        except ValueError:
            answer = Answer(422, {"detail": "Invalid JSON"})
        answer = answer or Answer(404, {"detail": "Not Found"})
        self.tell(f"{self.command} {url.path} {answer.status}{_reason(answer)}")
        self._answer(answer)

    def _stream(self, token: str, query: dict[str, list[str]]) -> None:
        with self.cloud.lock:
            session = self.cloud.session
            known = session is not None and session.token == token
            open_ = known and query.get("agent_instance_id") == [session.id]
        if not open_:
            self._answer(refusal(403, "agent_connection_inactive", "No active edge agent session."))
            return
        self.tell("GET /agent/stream 200")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        while True:
            self.wfile.write(b"event: heartbeat\ndata: {}\n\n")
            self.wfile.flush()
            if self.closing.wait(HEARTBEAT_S):
                return

    def log_message(self, format: str, *args: Any) -> None:
        """`tell` says it, without the query."""

    do_GET = do_POST = do_DELETE = _serve


def _reason(answer: Answer) -> str:
    """The word that tells one refusal from another in the log; never a token or a code."""
    if not isinstance(answer.body, dict):
        return ""
    detail = answer.body.get("detail")
    word = answer.body.get("error") or (detail.get("code") if isinstance(detail, dict) else "")
    return f" {word}" if word else ""


class _Server(ThreadingHTTPServer):
    daemon_threads = True

    def handle_error(self, request: Any, client_address: Any) -> None:
        """The other side hung up; what matters shows in the state."""


@contextmanager
def running(
    cloud: Cloud, *, host: str = "127.0.0.1", port: int = 0, tell: Callable[[str], None] = print
) -> Iterator[int]:
    """Serves the cloud until the block ends; gives the port."""
    closing = threading.Event()
    handler = type("Handler", (_Handler,), {"cloud": cloud, "tell": staticmethod(tell), "closing": closing})
    server = _Server((host, port), handler)
    port = server.server_address[1]
    cloud.web_url = cloud.web_url or f"http://127.0.0.1:{port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        yield port
    finally:
        closing.set()
        server.shutdown()
        server.server_close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=18080)
    parser.add_argument("--place", choices=["not_chosen", "cloud", "moving_here", "computer"], default="cloud")
    parser.add_argument("--goodbye", type=float, default=0.0, help="seconds the cloud machine takes to leave")
    options = parser.parse_args()
    cloud = Cloud(place=options.place, goodbye_s=options.goodbye)
    try:
        with running(
            cloud, host=options.host, port=options.port, tell=lambda line: print(line, flush=True)
        ) as port:
            print(f"The fake cloud answers on {options.host}:{port}", flush=True)
            threading.Event().wait()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
