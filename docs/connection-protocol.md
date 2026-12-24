# Cloud connection protocol

When the agent is paired with a SellerClaw cloud (or any compatible control plane), it keeps the link alive over **HTTP polling**: the agent opens the session, heartbeats every ~10 seconds, and runs whatever command the server hands back. There is **no inbound traffic** to the agent — only outbound HTTPS from the user's machine.

This document describes the protocol from the **agent's perspective**: what it sends, what it expects in return, how it stores state, and how it recovers from errors. The server-side implementation is out of scope for this repository.

## Principles

- The agent initiates the connection — no public IP or open ports are required on the host.
- Each user has **at most one active edge session** at a time. While one is live, `connect` from another instance is refused with 409 (see [Refusals](#refusals-protocol-10)); the same instance reconnecting after a restart is let in once its old session has gone or turned stale.
- Commands arrive via **pull**: the agent fetches them as part of the next ping.
- Session state (online/offline) is ephemeral on the server side. The agent treats its own session ID as the source of truth for "am I still the active instance".

## Files on disk

The agent stores these files in `SELLERCLAW_DATA_DIR` (default `/data`):

```text
SELLERCLAW_DATA_DIR/
├── agent_token.json    — long-lived agent token (`sca_…`) and user metadata
├── edge_session.json   — agent_instance_id for the current session
├── cron_standby.json   — present only while another instance holds the session (cron standby)
├── state_owner.json    — the user whose state is on this machine; stays after a sign-out
└── state_restored_after_connect.json — which sign-in (a hash of the token) the cloud's sign-in copies were compared for, and the SHA-256 of the copies last sent or taken here
```

`agent_token.json` is written atomically (temp file + rename) and holds `agent_token`, `user_id`, `user_email`, `user_name`, and `connected_at`. There is **no** user JWT and **no** refresh token on the agent. `edge_session.json` is cleared whenever the server rejects the session (HTTP 401 `agent_session_invalidated`) so the next iteration reconnects from scratch.

## Agent authentication

Sign-in (CLI password prompt or device flow) exchanges user proof for an **agent-scoped** token via cloud routes under `POST /agent/auth/*`. The agent persists that token in `agent_token.json` (or uses `AGENT_API_KEY` from the environment as an override for the same value). The desktop program signs in the same way before the agent is installed and hands the result over (`POST /auth/token` on the control plane, see [the CLI guide](./cli.md#for-the-desktop-program)).

The agent sends `Authorization: Bearer <agent_token>` on every cloud request. There is **no** token refresh path: on **401** the client treats auth as invalid, clears local `agent_token.json` (and related session state where applicable), and waits until the user signs in again. A revoked token means the owner's agent runs somewhere else now (moved to another machine, replaced on a redeploy, signed out), so the agent also **stops OpenClaw** (protocol 10) — its Telegram and WhatsApp must never answer from two machines — and goes on cron standby.

**Server-side invalidation:** calling `POST /agent/connection/disconnect` with `revoke_tokens: true` revokes the agent token it is called with (older SellerClaw clouds revoked every agent token of the account), so a copied `agent_token.json` stops working even if the file still exists locally. Provisioning a SellerClaw cloud machine revokes the account's other agent tokens.

## Session lifecycle

### 1. Connect

```text
Agent                                   Server
  |                                       |
  |  POST /agent/connection/connect       |
  |  { agent_version, protocol_version,   |
  |    runs_on, openclaw_status }         |
  |-------------------------------------->|
  |                                       |  — cancels in-flight commands of the
  |                                       |    previous session (PENDING → CANCELLED,
  |                                       |    DELIVERED → FAILED)
  |                                       |  — issues a fresh agent_instance_id
  |                                       |  — stores session state
  |  { agent_instance_id }                |
  |<--------------------------------------|
  |                                       |
  |  Writes edge_session.json             |
```

Reconnecting after a restart is automatic: the server invalidates the previous session and cleans up its unfinished commands.

Protocol 10 adds two optional fields (older agents send neither; servers must accept a body without them):

- `runs_on` — `"cloud"` on a SellerClaw cloud machine (Fly sets `FLY_MACHINE_ID` itself; `SELLERCLAW_RUNS_ON=cloud` says the same), `"computer"` anywhere else. A hint only: the cloud trusts the token it issued to its own machine more.
- `openclaw_status` — `"running"` (a gateway already up or coming up) or `"stopped"`, from the supervisor probe; left out when it cannot be told (FATAL / BACKOFF / supervisorctl unreachable). The cloud starts a stopped agent on its own and does not send START to one already running (a reconnect after a network blip).

On the **first** accepted `connect` after a sign-in, while OpenClaw is stopped, the agent asks for the browser sign-in backup and the WhatsApp session copy (`GET /agent/connection/state-backup`, `GET /agent/connection/whatsapp/session`) in the background. It takes a copy when this machine has none — the entrypoint restore at container start had no token yet on a fresh install — or when another machine wrote it: its SHA-256 differs from the one this machine last sent or took (`state_restored_after_connect.json`). Otherwise the files here are the newest and stay. Once per sign-in; a machine that started empty and got everything at container start does not ask again. A `start` / `restart` waits for it at most 40 s, then starts without it, and files that were already here are not replaced any more.

Until the copies were compared for the present sign-in the agent does not upload its own, so an older copy never replaces a newer one.

### Refusals (protocol 10)

`connect` may answer **409** with `{"detail": {"code", "message"}}`. The agent treats all four the same way — no session, cron standby, retry after 10 / 20 / 30 s (capped at 30 s) — and keeps the code of the last refusal in the ping loop's state (`GET /health` → `tasks.ping_loop.last_error_code`; `null` after an accepted ping), so `sellerclaw-agent login` / `status` can tell the owner what is going on:

| `detail.code` | Meaning |
|---|---|
| `agent_connection_already_active` | Another instance holds the owner's session. |
| `agent_runs_in_cloud` | The owner's agent runs on a SellerClaw cloud machine and no move to this computer was asked for. `sellerclaw-agent login` offers the move. |
| `agent_move_in_progress` | A move to this computer is under way; the cloud machine is still handing over (it got `disconnect`). The next `connect` after it has gone is accepted. |
| `agent_runs_on_computer` | This is a cloud machine, but the owner's agent runs on their computer now: an old machine must not take the session back. |

### Moving the agent to this computer

`POST /agent/hosting/move-here` (agent token, no body) asks the cloud to move the owner's agent to the machine making the call → `200 {"status": "moving" | "moved" | "already_here"}`. `moving`: the cloud machine keeps working until this one connects, then gets `disconnect` (it stops, uploads its backups, says goodbye) and is switched off; meanwhile `connect` answers `agent_move_in_progress`. `moved`: there was no cloud machine to wait for. The agent calls it from `sellerclaw-agent login` after the owner said yes (local `POST /hosting/move-here` on the control plane relays it).

### 2. Ping loop

`run_edge_ping_loop` runs in the agent's FastAPI lifespan. Every ~10 seconds it:

1. Ensures an agent token is available (`agent_token.json` or `AGENT_API_KEY`) — otherwise sleeps.
2. Probes the local OpenClaw program via `supervisorctl status` (→ `running` / `stopped` / `starting` / `error`).
3. Probes the **edge browser** stack (KasmVNC supervisord program + Chrome DevTools `GET http://127.0.0.1:<debug-port>/json/list`) and attaches an optional `browser` object to each ping when `protocol_version >= 2`.
4. Creates a session with `POST /connect` (with `runs_on` / `openclaw_status`) if `edge_session.json` is missing; the first one after a sign-in starts the post-connect restore.
5. Sends `POST /agent/connection/ping` with the current status, optional `browser`, and `command_result: null`.
6. If the response contains `pending_command`, executes it (see [Commands](#commands)).
7. Sends a second ping with the `command_result` (and the latest `browser` probe) so the server can move the command to COMPLETED or FAILED.

```text
POST /agent/connection/ping
{
  "agent_instance_id": "...",
  "agent_version": "0.1.0",
  "protocol_version": 10,
  "openclaw_status": "running",
  "openclaw_error": null,
  "browser": {
    "status": "running" | "stopped" | "starting" | "error",
    "kasmvnc_running": true,
    "chrome_running": true,
    "error": null,
    "pages": [
      { "url": "https://example.com/path", "title": "Tab title", "type": "page" }
    ]
  },
  "command_result": null,
  "whatsapp": {
    "linked": true,
    "connected": true,
    "self_e164": "+15550001111",
    "logged_out": false,
    "observed_at": "2026-10-14T09:00:00+00:00"
  }
}

→ 200 { "pending_command": { "command_id", "command_type", "issued_at" } }
   or  { "pending_command": null }
```

`whatsapp` (protocol v5) is the WhatsApp channel as OpenClaw's `channels.status` last reported it. A
background task reads it every 30 s (only while the channel is configured) so a busy gateway never
delays the ping; the ping sends the last value with the time it was observed. It is **omitted**
while the channel is not configured, OpenClaw is stopped, or nothing has been observed yet —
servers must read a missing field as "not reported", never as "unlinked". `linked` is `null` while
the plugin's auth files are being written; `logged_out` means WhatsApp revoked the linked device.

`ai_subscription` (protocol v9) is the owner's own AI plan powering the agent, when one is connected
on this machine (`sellerclaw-agent connect claude|chatgpt`): `provider` (`claude` / `chatgpt`), `state`
(`connected`, `limit_reached` — the agent waits until `resumes_at` — or `signed_out`), `plan`, the
models the lineup resolved to (`main_model`, `specialist_model`) and the usage `windows`
(`{window: "5h" | "week", used_percent, reset_at}`) with `limits_observed_at`, when the plan last
reported them. A background monitor refreshes it every minute; Claude's windows come from the
`rate_limit_event` lines Claude Code itself prints while the agent works, so `limits_observed_at` can
be hours older than `observed_at` (when the monitor looked). It never carries
the account's identity or any credential. **Omitted** = the agent runs on credits.

`browser` is **omitted** by agents speaking `protocol_version` 1, or when the probe is skipped; servers must treat it as optional for backward compatibility. Page list is capped (≤20 URLs; URL length truncated server-side as applicable).

The server considers the agent **offline** when it has not pinged for longer than its `stale_after_seconds` threshold (60 s on SellerClaw cloud). That status is virtual — it is computed on read, not written anywhere.

### 3. Disconnect

- **Graceful.** Agent calls `POST /agent/connection/disconnect`. The server marks the session as `disconnected` with reason `graceful`. On a normal shutdown (container stop, `sellerclaw-agent update`) the agent sends it with `revoke_tokens: false`, keeping its token for the next start.
- **Timeout.** Agent simply stops pinging. The server virtually marks it `disconnected` with reason `timeout` on the next status read.
- **After a kill** (a power cut, a crash of the computer). Nobody said goodbye, and the server still takes pings for the old session, but it starts OpenClaw only on a `connect`. So a process that finds the session of the one before it, with OpenClaw stopped, first closes that session (`POST /agent/connection/disconnect`, `revoke_tokens: false`) and then connects anew. With OpenClaw running (only the agent server was restarted) it goes on with the session it finds.
- **Replaced.** Provisioning a new SellerClaw cloud machine closes the current session with reason `replaced` and revokes the old machine's token.
- **After a `disconnect` command.** The agent stops OpenClaw, uploads the browser sign-in backup and the WhatsApp session, calls `POST /agent/connection/disconnect` (`revoke_tokens: true`), clears `edge_session.json` and **goes quiet**: the agent server keeps running, but this instance does not reconnect until someone signs in on it again (its token was just revoked) or the machine is recreated.
- **Signed out here** (`sellerclaw-agent logout`, `POST /auth/disconnect` on the control plane). The agent calls `POST /agent/connection/disconnect` (`revoke_tokens: true`), clears `agent_token.json` and `edge_session.json`, goes on cron standby and stops OpenClaw, as after a revoked token.
- **Signed in as another user.** The previous sign-in is cleared, OpenClaw is stopped and that user's local state is removed before the new sign-in is saved, so the next `connect` says `openclaw_status: "stopped"` and the cloud starts OpenClaw for the new user. A `start` / `restart` / `update_manifest` still under way for the previous user ends as `failed`.
- **Suspended by user.** The user can pause the agent through the cloud (`POST /user/agent/connection/disconnect`). The next `connect` / `ping` returns **403 `agent_suspended`** until the user resumes. The agent does **not** clear `agent_token.json` — it logs the state and retries on a long interval (~30 seconds).

## Commands

### Supported types

| Type | What the agent does |
|------|---------------------|
| `start` | Pulls the current manifest (`GET /edge-manifest`), stores it locally, renders the OpenClaw bundle, starts the `openclaw` program via supervisord. Rejected if the process is already running (`openclaw_already_running`). |
| `stop` | Stops and releases the OpenClaw program. Idempotent if it is already stopped. |
| `restart` | `stop` + `start`. If nothing was running, behaves like `start`. |
| `disconnect` | `stop` + backups (browser sign-ins, WhatsApp session) + `POST /disconnect` (`revoke_tokens: true`), then quiet (see [Disconnect](#3-disconnect)). The local FastAPI server keeps running; the instance reconnects only after a new sign-in on it. |
| `open_browser` | Starts KasmVNC + `gost` via supervisord, waits for the configured X11 socket, launches Chrome via `OPENCLAW_CHROME_LAUNCHER` (default `/usr/local/bin/openclaw_chrome`). **Rejected** while OpenClaw gateway is `running` (`openclaw_running_browser_command_rejected`). |
| `close_browser` | Best-effort `pkill` of Chrome/Chromium, then `supervisorctl stop` for KasmVNC and `gost`. Also cancels a running browser-view tunnel. Idempotent. |
| `update_manifest` | Pulls the current manifest, stores it, rebuilds the bundle and applies it in place (`openclaw_start apply-bundle`; OpenClaw hot-reloads). Skipped when the bundle on disk already matches. A proxy change is refused — it needs `restart`. |
| `whatsapp_link` | (protocol v5) Fetches the open link attempt (`GET /agent/connection/whatsapp/link` → `{login_id, force}`; 404 → **rejected**), starts the link runner in the background and acks `completed` at once. The runner waits (up to 5 min) for the WhatsApp plugin to load, calls the gateway's `web.login.start` / `web.login.wait`, and reports every step to `POST /agent/connection/whatsapp/link/{login_id}` (`preparing` → `qr` with a PNG data URL, as often as WhatsApp rotates it → `connected` with `self_e164`, or `failed` with a `reason` / `expired`). A 404 from that endpoint stops it. |
| `whatsapp_logout` | (protocol v5) Calls `channels.logout` while the plugin is loaded (stops the channel and deletes its credentials; WhatsApp itself is not told, so the phone lists the device under Linked devices until the owner removes it — without the keys it can no longer be used), deletes `~/.openclaw/credentials/whatsapp/`, and `DELETE /agent/connection/whatsapp/session`. Any gateway error other than "plugin not loaded" / "OpenClaw down" fails the command. Independently, the session backup loop deletes the local session once the applied manifest carries no WhatsApp numbers (one saved before the present sign-in does not count), so Disconnect holds even when this command was never delivered. |
| `ai_subscription_disconnect` | (protocol v10) Back to SellerClaw credits — what `sellerclaw-agent disconnect` does, for the web panel's **Switch to credits**. No payload. Acks `completed` at once, then on the supervisor executor (the queue START / STOP / RESTART run on, so it never races one) forgets the plan choice, signs the plan out on this machine and rebuilds the config: a reload for Claude; for ChatGPT a gateway restart **only while OpenClaw is running** (a stopped agent stays stopped; its next start drops the sign-in). The next pings carry no `ai_subscription`. |
| `browser_stream` | (protocol v3) Fetches the active browser-view session (`GET /agent/browser-view/session`), ensures the KasmVNC stack is up (standalone `open_browser` path when OpenClaw is stopped; **rejected** when OpenClaw runs without an open browser), then keeps an outbound websocket tunnel dialed to `wss://…/agent/browser-view/tunnel?session_id=…`. After the cloud sends the text frame `attach`, the agent opens `ws://127.0.0.1:6080/websockify` (Basic auth `user`/`VNC_PASSWORD`, `Origin` header, `binary` subprotocol, client pings disabled) and pipes bytes both ways. Redials while the session exists; stops on close code `4001` or denial 401/404/410. |

### WhatsApp session copy

The linked WhatsApp session lives in `~/.openclaw/credentials/whatsapp/`, which managed machines
and one-command installs lose on every recreate. The agent keeps a copy in the cloud, separate from
the browser sign-in backup so neither overwrites the other:

- `POST /agent/connection/whatsapp/session` (gzip tar) — after the files have been quiet for 60 s,
  at most every 5 min (15 min at the latest for a busy account), immediately-after-settling once a
  link completes. Every `*.json` must parse, so a file caught mid-write is never uploaded.
- `GET /agent/connection/whatsapp/session` — read by `restore_state` at boot when no local
  `creds.json` exists, and on the first connect after a sign-in (see [Connect](#1-connect)); also on a clean start (`RESET_STATE=1`): the link is the assistant's identity,
  not memory.
- `DELETE /agent/connection/whatsapp/session` — on logout.

These endpoints and the state backup refuse OAuth-connector and CLI tokens (403 `agent_runtime_only`).

### Recurring tasks: OpenClaw cron (protocol v7)

OpenClaw's own cron scheduler is the only engine for recurring tasks. While the machine lives, its
cron store (SQLite in `~/.openclaw/state/`) is the truth; the cloud keeps a durable copy for its UI,
the run history, and to put the jobs back on a fresh machine (managed machines have no volume and
lose the store on every recreate). The `sellerclaw-ui` plugin does the reporting from inside the
gateway, following OpenClaw's "Safe external cron projection" pattern (`cron_reconciled` adopts
the scheduler, `cron_changed` only asks one latest-state worker to re-read it).

Only jobs the cloud mirrors leave the machine: no `declarationKey`, or one starting with
`sellerclaw:job:`, and not a system `heartbeat` payload. Foreign namespaces (`heartbeat:*`,
`memory-core:*`) are never reported or touched.

Agent → cloud (agent token; an older cloud answering 404 / 405 / 501 is skipped quietly):

- `POST /agent/cron/state` — the complete snapshot, after every reconciliation, every cron change
  and every 30 minutes:
  `{"store_epoch": str, "seq": int, "jobs": [<job as cron.list returns it>], "removed_job_ids": [str]}`.
  `store_epoch` is a random id kept in `sellerclaw-cron-sync.json` next to the cron store, so it
  is lost together with it; `seq` grows across restarts within an epoch (`max(last + 1, now_ms)`).
  `removed_job_ids` are ids from `removed` events not yet carried by an accepted snapshot. The cloud
  answers `{"accepted": bool, "restore": [<cron.add params>]}`; the plugin adds each restore item
  through the scheduler, at least 2.1 s apart, and skips one-shot (`at`) jobs whose moment has
  passed. `declarationKey` makes a repeated add harmless.
- `POST /agent/cron/runs` — `{"runs": [<cron.runs entry>]}`: each `finished` event as it happens,
  and after each reconciliation (or a run report given up on) the last 20 runs of every mirrored
  job, read by the agent server over the gateway's `cron.runs` RPC. The cloud merges repeats on
  `(jobId, runAtMs)`.
- `POST /agent/cron/commands/{request_id}` — the outcome of one command (below):
  `{"ok": bool, "error": str|null, "store_epoch": str|null, "job": <job>|null, "run_id": str|null}`.
- `POST /agent/cron/snapshot` (the pre-v7 report) is no longer sent.

Cloud → agent: the SSE frame `event: cron_command` on `/agent/stream` (or the legacy
`/agent/chat/stream`), data
`{"request_id", "user_id", "action": "add"|"update"|"remove"|"run", "job_id", "job", "patch"}`.
The agent runs each frame as its own task (the stream never waits), one at a time, drops a
repeated `request_id`, and executes it through the plugin: `add` → `cron.add(job)`, `update` →
`cron.update(job_id, patch)`, `remove` → `cron.remove(job_id)` (an unknown id is a success). `run`
is a forced run over the gateway's own `cron.run` RPC (`mode: "force"`), sent by the agent server:
a run started through the plugin service's scheduler handle dies at once in OpenClaw 2026.10.9.
None of them touches a system job (`heartbeat:` / `memory-core:` keys). `job` in the answer is the job as stored after
`add` / `update`. The `scheduled_run` and `feasibility_check` frames of the retired cloud scheduler
are ignored.

**Replaced instance.** When `connect` is refused with 409 `agent_connection_already_active`,
another instance holds the owner's session; a 401 on the agent token (a machine replaced on a
redeploy) means the same. The agent then goes on cron standby (persisted in
`SELLERCLAW_DATA_DIR/cron_standby.json` and in the plugin's state file): the mirrored jobs are
disabled, and nothing cron-related is posted any more — no snapshot, no runs, no command results,
no restore — so two machines never run the same task and the replaced one never overwrites the real
state. The next accepted ping lifts standby by starting over: the plugin drops every job it mirrors
and takes a new store epoch, so the cloud hands back the owner's current set — tasks deleted or
changed on the other instance meanwhile stay that way. A merely invalidated session
(`agent_session_invalidated`) that reconnects is not standby.

**Active confirmation.** The agent server confirms on every accepted ping that this instance holds
the session (the plugin's standby route with `standby: false`). Until the plugin has heard it in its
own process it posts nothing cron-related: an instance waking up after another one took over learns
that only a ping later. Runs that finished meanwhile reach the cloud through the run backfill after
the first snapshot.

The bundle sets `cron.skipMissedJobs: true`: a recurring slot missed while the machine was off is
skipped, not caught up at boot.

### Staff side questions (protocol v8)

SellerClaw staff ask the owner's agent about one chat from the admin panel; the owner and the chat
never see it.

Cloud → agent: the SSE frame `event: session_question` on `/agent/stream` (or the legacy
`/agent/chat/stream`), data `{"request_id", "session_key", "question", "timeout_ms"}`. The agent
runs each frame as its own task, one at a time, drops a repeated `request_id`, and posts
`{sessionKey, question, timeoutMs}` (budget clamped to 5–120 s, 45 s by default) to the plugin's
`POST /api/channels/sellerclaw-ui/session/question`. The plugin answers from a read-only copy of the
session (OpenClaw `runtime.subagent.forkSession`): tools denied, no transcript written, nothing
delivered. OpenClaw forks only a session that ran a turn since the gateway started.

Agent → cloud: `POST /agent/session-questions/{request_id}` —
`{"ok": bool, "answer": str|null, "error": str|null, "usage": {"input_tokens", "output_tokens",
"total_tokens", "cost_usd"}|null}`; an unmeasured part is `null`, and a zero cost (a model OpenClaw
has no price for) is sent as `null`. An instance on cron standby neither answers nor reports.

### Command lifecycle (server view)

```text
             ┌─────────┐
             │ PENDING │  user or automation enqueued the command
             └────┬────┘
                  │
        ┌─────────┼──────────────┐
        │         │              │
        ▼         ▼              ▼
  ┌──────────┐ ┌───────────┐ ┌──────────┐
  │ DELIVERED │ │ CANCELLED │ │ CANCELLED │
  │           │ │ (user)    │ │ (expired) │
  └────┬──────┘ └───────────┘ └───────────┘
       │
  ┌────┼─────────────┐
  │    │             │
  ▼    ▼             ▼
┌──────────┐ ┌─────────┐ ┌───────────┐
│ COMPLETED │ │ FAILED  │ │ TIMED_OUT │
└──────────┘ └─────────┘ └───────────┘
```

Constraints the agent can observe in the wild:

- The server allows **at most one active command** (PENDING or DELIVERED) per user.
- Conflicting lifecycle commands (e.g. `start` while `stop` is active) are rejected at enqueue time.
- DELIVERED commands time out on the server side if the agent does not confirm within ~60s.

### Reporting results

After executing a command, the agent sends a second ping with:

```json
{
  "command_result": {
    "command_id": "...",
    "outcome": "completed" | "failed" | "rejected",
    "error": "optional human-readable message"
  }
}
```

`rejected` is used when the agent refuses to run the command (e.g. `openclaw_already_running`). `failed` covers runtime errors (Docker unreachable, bundle render error, etc.).

## Error handling

### 401 (agent token revoked)

Any other 401: the token is dead. The agent clears `agent_token.json` and `edge_session.json`, goes on cron standby and stops OpenClaw (protocol 10), then waits for a new sign-in. With the token coming from `AGENT_API_KEY` (a cloud machine) it cannot recover on its own and logs an error.

### 409 refusals

See [Refusals (protocol 10)](#refusals-protocol-10): wait, retry, never clear the token.

### 401 `agent_session_invalidated`

The server dropped the session (replaced by another instance or expired). The agent:

1. Clears `edge_session.json`.
2. On the next iteration, calls `POST /connect` to register a fresh session.

### 403 `agent_suspended`

The user paused the agent from the cloud. Behaviour:

1. The agent does **not** clear `agent_token.json` or the session file.
2. It logs a warning and backs off to a long interval (`ping_interval_when_suspended`, ~28–30 seconds).
3. When the user resumes, the next `connect` succeeds.

Older agents that don't special-case this code fall into the generic error backoff (10 / 20 / 30 s, capped at 30 s). Behaviour degrades gracefully — no tight retry loop.

### Docker / bundle errors

If the combined runtime image is unreachable, the supervisord program fails to start, or the bundle renderer raises, the agent returns `failed` with the error string. For manual `POST /openclaw/*` calls on the control plane, the same error surfaces in the HTTP response body.

### Network failures

Any transport error (timeout, 5xx, DNS) is treated as transient: the agent logs a warning and retries on the next cycle. The server's `stale_after_seconds` window is what eventually flips the user-visible status to "offline".

## Protocol version

Every ping carries `protocol_version` — the agent's own constant, not the value saved with the edge session at connect (a session saved by an older agent survives an upgrade on a persistent `/data`). The current agent version is **10**:

- **10** — `connect` carries `runs_on` and `openclaw_status`; the agent waits out the 409 refusals `agent_runs_in_cloud` / `agent_runs_on_computer` / `agent_move_in_progress` like `agent_connection_already_active` and reports the code in `/health`; understands `ai_subscription_disconnect` (the cloud offers **Switch to credits** only to agents at `>= 10`); stops OpenClaw when its token is revoked; restores browser sign-ins and WhatsApp on the first connect after a sign-in.
- **9** — may run on the owner's own ChatGPT / Claude plan and reports it in every ping (`ai_subscription`).

- **8** — understands a `steer` hook envelope: `{"endpoint": "steer", "hookId", "body": {sessionKey, text, idempotencyKey}}` hands the text to the session's active run at its next step (OpenClaw `steerActiveRun`) instead of starting a turn; it is reported back like any named hook, with `delivered: false` (and the reason) when no run took it — the session is never woken. Also answers `session_question` frames (see [Staff side questions](#staff-side-questions-protocol-v8)). The cloud sends both only to agents at `>= 8`.
- **7** — OpenClaw's native cron is the only scheduler: the agent reports its cron store (`/agent/cron/state`, `/agent/cron/runs`), restores the jobs the cloud hands back, executes `cron_command` frames and answers them on `/agent/cron/commands/{request_id}`, and goes on cron standby when another instance holds the session (see [Recurring tasks](#recurring-tasks-openclaw-cron-protocol-v7)). It no longer understands `scheduled_run` / `feasibility_check` and no longer sends `/agent/cron/snapshot`. The cloud offers its scheduled-task actions only to agents at `>= 7`.
- **6** — understands a `send` hook envelope: `{"endpoint": "send", "hookId", "body": {channel, to, message, agentId?, idempotencyKey}}` goes to the gateway's `send` RPC — the text is delivered to the messenger as written, with no agent turn, and mirrored into the agent's conversation with that chat — and is reported back like any named hook. The cloud sends its notifications to WhatsApp only to agents at `>= 6` (an older agent would turn them into a model run that answers nothing).
- **5** — understands `whatsapp_link` / `whatsapp_logout` and sends `whatsapp` in the ping (the cloud gates WhatsApp linking on `>= 5`).
- **4** — understands a hook envelope (forwards a named `/hooks/agent` hook and reports back on it).
- **3** — understands `browser_stream` and the browser-view tunnel dial-back (the cloud gates the remote browser view on `>= 3`).
- **2** — optional `browser` telemetry. **1** remains valid.

Older agents simply never receive the newer commands. Servers may refuse clients whose version they no longer support; the agent in turn can gate behaviour on the server version exposed in future responses.

## Security notes

- The agent never opens inbound ports — only outbound HTTPS.
- Credentials are stored on disk under `SELLERCLAW_DATA_DIR` with atomic writes.
- Every ping includes `agent_instance_id`; the server uses it to reject replays from superseded sessions.
- Commands are scoped to the `user_id` of the bearer token, so one user cannot drive another user's agent even with a compromised session ID.

## See also

- [Documentation index](./README.md)
- [CLI reference](./cli.md)
- [Agent manifest contract](./contracts/agent-manifest.md)
