# ---- Base image: browser automation runtime for OpenClaw ----
#
# Multi-stage build:
#   base    – used directly by local (docker compose)
#   staging – adds the staging entrypoint (fly.io)
#
# To update: check https://github.com/openclaw/openclaw/pkgs/container/openclaw/versions
# Override either ARG from docker-compose to test against a different version.
#
# OPENCLAW_REPO:
#   Default = upstream ghcr.io/openclaw/openclaw (= what `openclaw doctor` ships).
#   Override to ghcr.io/sellerai-com/openclaw-pinned when consuming our own
#   pinned builds (see runtime/build-openclaw-pinned.sh and the
#   `.github/workflows/openclaw-pinned.yml` CI workflow).
#
# OPENCLAW_TAG:
#   Default = pinned upstream release.
#   Override to `pinned-<sha10>` for our reproducible from-source builds.
#
# WHY pinned builds: ghcr.io's `:main` tag on the upstream repo lags by weeks
# (snapshot from 2026-03-26 at time of writing) and fails our config schema
# validation. To consume an unreleased upstream commit (e.g. PR #84006
# generated-media direct fallback, merged 2026-05-22), use the from-source
# workflow above.
ARG OPENCLAW_REPO=ghcr.io/openclaw/openclaw
ARG OPENCLAW_TAG=2026.12.20
FROM ${OPENCLAW_REPO}:${OPENCLAW_TAG} AS base

ENV OPENCLAW_PORT=7788
ENV OPENCLAW_CONFIG_PATH=/home/node/.openclaw/openclaw.json
ENV DISPLAY=:1
# Line-buffered Python stdout/stderr in Docker (diagnostics + session tail).
ENV PYTHONUNBUFFERED=1
# OpenClaw runtime tuning lives here (not in sellerclaw control plane).
# Operators can override per deployment via Fly app config / compose env.
# 2560 MB covers ~1.6 GB agent-bootstrap RSS with headroom (see openclaw_start).
ENV OPENCLAW_NODE_MAX_OLD_SPACE_SIZE_MB=2560
# Extra cgroup startup logging; default off, turn on for capacity debugging.
ENV OPENCLAW_DIAGNOSTICS=0
# Output an `exec` command may return once it has been backgrounded. OpenClaw defaults this to
# 30k chars while a command that finishes in the foreground may return 200k — so the same command
# silently loses data for taking a few seconds longer, and it loses it from the *front*: the cap
# keeps the tail, so JSON arrives starting mid-object. Worse, the truncation notice is only
# printed when nothing at all survived, so an agent reading a clipped response cannot tell.
# Matching the foreground cap removes the surprise. Polling drains the buffer, so a larger cap
# does not multiply cost across polls — it only stops discarding.
ENV OPENCLAW_BASH_PENDING_MAX_OUTPUT_CHARS=200000

USER root

# KasmVNC (combined X server + VNC + web client), browser, gost proxy,
# nginx reverse proxy, supervisor process manager, fonts.
# `file` is here for the agent: it checks what it just downloaded with `file shot.png` by habit, and
# without the command every such check ended in exit 127 after a download that had worked — read
# back as a failed download.
# Architecture-aware: uses TARGETARCH (amd64 | arm64) provided by BuildKit.
ARG TARGETARCH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        ca-certificates \
        curl \
        file \
        fonts-liberation \
        fonts-noto-color-emoji \
        gettext-base \
        jq \
        nginx \
        python3 \
        python3-bs4 \
        supervisor \
        wget \
    && ln -sf /usr/bin/python3 /usr/bin/python \
    && if [ "$TARGETARCH" = "arm64" ]; then \
        apt-get install -y --no-install-recommends chromium; \
    else \
        wget -q -O /tmp/google-chrome.deb \
            https://dl.google.com/linux/direct/google-chrome-stable_current_amd64.deb \
        && apt-get install -y /tmp/google-chrome.deb \
        && rm -f /tmp/google-chrome.deb; \
    fi \
    && wget -q -O /tmp/kasmvnc.deb \
        "https://github.com/kasmtech/KasmVNC/releases/download/v1.4.0/kasmvncserver_bookworm_1.4.0_${TARGETARCH}.deb" \
    && apt-get install -y /tmp/kasmvnc.deb \
    && rm -f /tmp/kasmvnc.deb \
    && adduser node ssl-cert \
    && rm -rf /var/lib/apt/lists/*

# Playwright for whatever resolves the `playwright` package through NODE_PATH (scripts run in the
# container). OpenClaw's own browser tool does not use this copy: it imports `playwright-core` from its
# own /app/node_modules. Keep this ARG in lockstep with that version anyway, so both speak the same
# protocol to the one Chrome — when OPENCLAW_TAG moves:
#   docker run --rm --entrypoint sh ghcr.io/openclaw/openclaw:$OPENCLAW_TAG -c 'grep playwright-core /app/package.json'
# (openclaw 2026.12.20 pins playwright-core 1.64.1 exactly. The browser is the Chrome/Chromium the apt
# step above installs — hence PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD.)
# Unpinned before: `npm install -g playwright` took whatever npm called latest at build time, so the
# shipped version changed silently the first time the layer cache missed — a rebuild today would jump
# to 1.62.0 (Chromium 151) while every existing image runs 1.61.1 (Chromium 149).
ARG PLAYWRIGHT_VERSION=1.64.1
ENV PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1
ENV NODE_PATH=/usr/local/lib/node_modules
RUN npm install -g "playwright@${PLAYWRIGHT_VERSION}"

# gost proxy forwarder.
RUN wget -qO- "https://github.com/go-gost/gost/releases/download/v3.2.6/gost_3.2.6_linux_${TARGETARCH}.tar.gz" \
    | tar -xz -C /usr/local/bin gost \
    && chmod +x /usr/local/bin/gost

# Writable runtime directories for the node user.
# /home/node/.config must be node-owned: the agent server (uvicorn, runs as node)
# mirrors the sca_ agent token into ~/.config/sellerclaw/config.toml at startup via
# write_cli_config(). If .config is root-owned, that write fails with EACCES, the
# sellerclaw CLI has no token, and every agent CLI call gets `401 Missing bearer token`
# — which the agent then misreports to users (e.g. "No stores are connected").
RUN mkdir -p /opt/config-bundle /opt/openclaw-config /opt/openclaw-workspaces /opt/openclaw-plugins /home/node/.config \
    && chown -R node:node /opt/config-bundle /opt/openclaw-config /opt/openclaw-workspaces /opt/openclaw-plugins /home/node/.config

# Long-term memory: the official mem0 OpenClaw plugin, used in PLATFORM mode pointed at the cloud's
# Mem0-compatible adapter (config_generator enables it only when the manifest's memory block is on).
# Vendor the package AT the plugin load path (its openclaw.plugin.json must sit at the dir root, like
# our own plugins copied below) and install its deps in-image, offline at boot. Must stay root-owned
# (OpenClaw rejects config-origin plugins with non-root ownership).
# NOTE: the load path is what makes plugins.slots.memory resolve — dropping it hard-fails config
# validation ("plugin not found: openclaw-mem0") and the gateway won't boot. It does NOT register
# the plugin in OpenClaw's plugin registry, which is a separate concern the startup doctor checks —
# see the registry pre-build step further down.
# Pin exact version so image rebuilds are reproducible (check: npm view @mem0/openclaw-mem0 version).
#
# `--legacy-peer-deps` keeps the install to what platform mode loads. The plugin's only runtime
# dependency, `mem0ai`, declares every backend SDK it can drive as a peer dependency (Azure,
# Cloudflare, Google, LangChain, Mistral, Qdrant, pg, redis, natural, better-sqlite3, …), and npm 7+
# installs peers by default: 409 MB / 35k files. Only the OSS (self-hosted) mode imports any of them
# (`mem0ai/oss` and `better-sqlite3` behind dynamic imports); platform mode needs `mem0ai` itself,
# which pulls axios/openai/zod as ordinary dependencies. Skipping the peers leaves 33 MB / 3.8k files.
# That size is on the boot path: since OpenClaw 2026.9.5 every plugin load captures the plugin
# directory INCLUDING node_modules (copy + hash, for hot reload/rollback) and the gateway loads
# this plugin three times per start — with the full tree that was ~50 s of blocked event loop
# before the gateway could take a message, and the reload on an effort change hit the same wall.
ARG MEM0_OPENCLAW_PLUGIN_VERSION=1.0.13
RUN mkdir -p /opt/openclaw-plugins/openclaw-mem0 \
    && cd /opt/openclaw-plugins/openclaw-mem0 \
    && npm pack "@mem0/openclaw-mem0@${MEM0_OPENCLAW_PLUGIN_VERSION}" \
    && tar --strip-components=1 -xzf mem0-openclaw-mem0-*.tgz \
    && rm -f mem0-openclaw-mem0-*.tgz \
    && npm install --omit=dev --legacy-peer-deps --no-audit --no-fund \
    && node --input-type=module -e "await import('mem0ai')" \
    && chown -R root:root /opt/openclaw-plugins/openclaw-mem0


# Guard the bundled Telegram channel's dependency tree in the base image: it loads grammy, whose
# node-fetch/whatwg-url@5 shim requires `tr46`. That package was missing from
# ghcr.io/openclaw/openclaw:2026.8.1-beta.2 (and earlier), so the channel died at load time with
# `Cannot find module 'tr46'` (ERR_MODULE_NOT_FOUND) and every agent with Telegram enabled
# silently lost it — OpenClaw's own advice, `openclaw doctor --fix`, cannot help because the
# runtime never runs doctor. We used to repair it by copying tr46@0.0.3 into
# /app/node_modules/grammy/node_modules; 2026.9.1 installs its dependencies with pnpm (grammy is a
# symlink into /app/node_modules/.pnpm and has no nested node_modules), so that copy had nowhere to
# land and failed the build. The dependency itself is complete from 2026.8.2 on, so only the check
# remains: loading grammy the way the channel does is layout-agnostic (Node resolves through the
# real package path) and still fails loudly on 2026.8.1-beta.2, i.e. it would catch a regression.
# If it ever fires again, re-add a shim next to the whatwg-url that grammy actually resolves —
# look the path up at build time, never hard-code a node_modules layout.
RUN node --input-type=module -e "await import('grammy')"

# A message that meets a plugin being reloaded waits in our chat plugin and is sent again
# (isPluginReloadRefusal in plugins/sellerclaw-ui/src/run-outcome.ts). OpenClaw gives that refusal no
# code of its own, only this sentence: if it is worded anew, owners get failed messages again.
RUN grep -rqE 'Plugin \$\{[^}]+\} was reloaded or disabled' /app/dist --include='*.mjs' || \
    { echo "FATAL: OpenClaw no longer says 'Plugin <id> was reloaded or disabled' — find its new wording and update isPluginReloadRefusal in plugins/sellerclaw-ui/src/run-outcome.ts" >&2; exit 1; }

# Remove unused bundled extensions from the base image to speed up cold start.
# OpenClaw scans all directories in the bundled extensions dir at startup, even when
# allow/load filters are set, so the prune is about that scan, not disk: in 2026.9.1 the dir holds
# 62 extensions and we drop the 54 we do not use — ~6 MB of the ~12 MB total (older images were
# fatter; the per-extension code has since moved into the shared bundle / pnpm store).
# Keep only extensions referenced by the generated openclaw.json. This list must stay in
# sync with every provider used in an agent model ref (models.providers / agents.*.model)
# and every bundled plugin the config enables (plugins.allow + plugins.entries):
#   browser, telegram, litellm, memory-core   -> chat + tools + memory
#   anthropic, google                         -> back the `anthropic`/`google` providers
#                                                (model refs anthropic/claude-*, google/veo-*)
#   document-extract                          -> bundled plugin enabled for the PDF tool
#   web-readability                           -> article extraction for web_fetch; without it
#                                                every HTML page reaches the agent as whole-page
#                                                markdown (nav/footer/banners) cut at the fetch
#                                                char limit. Enabled in config_generator too —
#                                                keeping the dir alone does nothing.
#   advisor                                   -> reviews user-triggered runs and steers one short
#                                                correction on a clear wrong turn (a loop of
#                                                failing calls). Enabled by config_generator when
#                                                the manifest carries `advisor`.
#   deep-research                             -> the `deep_research` tool every agent holds (cited
#                                                multi-source research, OpenClaw 2026.11.10+).
#                                                Enabled in config_generator too.
#   openai                                    -> the owner's own ChatGPT plan: its device-code
#                                                sign-in and the `openai` provider the agent then
#                                                thinks on. Allowed in config only while that plan
#                                                is connected or its sign-in runs, so it stays
#                                                unloaded on credits.
# Our own two plugins (sellerclaw-ui, sellerclaw-web-search) are kept defensively only: they are
# COPYed into this directory further down, i.e. AFTER this prune runs. The entries cost nothing
# and stop a future reordering from silently deleting the product's own plugins.
# NOT here: WhatsApp. Since 2026.10 it is the external npm plugin @openclaw/whatsapp, installed into
# the plugin registry further down (next to mem0), never into this bundled root.
# Each provider/plugin extension registers itself at extension-load time; pruning it makes
# OpenClaw fail to resolve that provider's API or plugin even though the config references
# it — e.g. the google prune surfaced as `No video-generation provider registered for google`.
# The post-prune check turns silent drift into a build failure: if upstream renames or moves an
# extension we depend on, the name we keep matches nothing, the real dir is deleted as "unused",
# and the breakage only surfaces at runtime as a missing provider/plugin. Our own two plugins are
# deliberately not checked — they arrive later in the build.
RUN cd /app/dist/extensions && \
    keep="browser telegram litellm memory-core anthropic google document-extract web-readability deep-research advisor openai" && \
    ours="sellerclaw-ui sellerclaw-web-search" && \
    for dir in */; do \
        case " $keep $ours " in \
            *" ${dir%/} "*) ;; \
            *) rm -rf "$dir" ;; \
        esac; \
    done && \
    for name in $keep; do \
        [ -d "$name" ] || { echo "FATAL: bundled extension '$name' is not in the base image (renamed, moved into core, or dropped upstream) — update the keep list in runtime/Dockerfile" >&2; exit 1; }; \
    done

# Deep Research's model calls run at low reasoning.
# Its portable engine calls runtime.llm.complete without `reasoning`
# (extensions/deep-research/src/portable-tool.ts, still so upstream as of 2026.12.20), so every call
# runs at the model's default thinking. Reasoning models never answer in time that way: Kimi K3.1 Pro
# (the customers' default) needed 64 s for a plan step, and GLM-5.3 spent all 4,096 output tokens on
# reasoning and returned no answer, so every research came back empty ("The model did not produce a
# complete response"). With `low` both answered valid JSON in ~23 s (local replay, 25.11.2026). `low`
# is a level every route we run accepts (LiteLLM groups, Claude and ChatGPT plans); an unsupported
# level would make the host reject the call.
# Until 2026.12.17 this step also gave each call a time limit: the call passed no
# `execution.timeoutMs`, so the host cut it at its default of 30 s. Upstream now passes the research's
# remaining time (`timeoutMs:<request>.budget?.durationMs`; the job runner always fills it in, 180 s
# by default) — what our 600 s per-call cap came to anyway, since the research deadline aborts
# everything. The build checks that upstream limit is still there: if it goes, the 30 s cut is back
# and the time-limit patch has to return.
# The checks fail the build when upstream changes the call, so the patch is revisited on every
# OpenClaw bump; drop it once upstream passes a reasoning level.
RUN target="$(grep -l 'You are an evidence extraction function' /app/dist/*.mjs)" && \
    [ "$(printf '%s\n' "$target" | grep -c .)" = 1 ] || { echo "FATAL: Deep Research's model call is not in exactly one /app/dist module — revisit its patch in runtime/Dockerfile" >&2; exit 1; } && \
    [ "$(grep -oE 'isolated-agent-runtime`,timeoutMs:[A-Za-z_$][A-Za-z0-9_$]*\.budget\?\.durationMs\}' "$target" | wc -l)" = 1 ] || { echo "FATAL: Deep Research's model call no longer takes its time limit from the research budget — upstream changed it; revisit its patch in runtime/Dockerfile" >&2; exit 1; } && \
    sed -i \
        -e 's/maxTokens:4096,systemPrompt:`You are an evidence extraction function\./maxTokens:4096,reasoning:`low`,systemPrompt:`You are an evidence extraction function./' \
        "$target" && \
    [ "$(grep -o 'maxTokens:4096,reasoning:`low`,systemPrompt:`You are an evidence extraction function' "$target" | wc -l)" = 1 ] || { echo "FATAL: Deep Research's model call changed upstream — revisit its patch in runtime/Dockerfile" >&2; exit 1; } && \
    node --check "$target"

# OpenClaw's background reviews of scheduled tasks are off.
# Since 2026.12.18 the engine starts a hidden model run after a task's fifth successful run (at most
# one a day per agent) to suggest a better version of the task. It spends the owner's credits, may run
# commands under the task's own rights with only the prompt telling it to just read, and leaves its
# suggestion in OpenClaw's own Control UI, which our owners never see. No setting turns it off (checked
# in 2026.12.20, 2026.12.21-beta.3 and upstream main, 25.12.2026). The patch makes the function that
# starts a review leave at once, the way it already does while another review of the agent is running;
# the tasks themselves run before it and are not touched.
# The checks fail the build when upstream changes the function; drop the patch once a setting exists.
RUN target="$(grep -lE 'function startCronRunReview\(' /app/dist/server-cron-*.mjs)" && \
    [ "$(printf '%s\n' "$target" | grep -c .)" = 1 ] || { echo "FATAL: startCronRunReview is not in exactly one /app/dist/server-cron module — OpenClaw changed its automation reviews; revisit their patch in runtime/Dockerfile" >&2; exit 1; } && \
    sed -i -E \
        -e 's/function startCronRunReview\(([A-Za-z_$][A-Za-z0-9_$]*),[A-Za-z_$][A-Za-z0-9_$]*\)\{/&\1.release();return;/' \
        "$target" && \
    [ "$(grep -oE 'function startCronRunReview\([^)]*\)\{[A-Za-z_$][A-Za-z0-9_$]*\.release\(\);return;' "$target" | wc -l)" = 1 ] || { echo "FATAL: startCronRunReview changed upstream — revisit the automation review patch in runtime/Dockerfile" >&2; exit 1; } && \
    node --check "$target"


# Pre-build OpenClaw's persisted plugin registry with the vendored mem0 plugin already installed.
#
# Managed machines run volumeless, so /home/node/.openclaw — which holds the registry
# (state/openclaw.sqlite) — ships entirely from this image; nothing restores it at boot. Without a
# pre-built registry every cold start reports "Persisted plugin registry is missing or stale" and
# the startup doctor re-downloads @mem0/openclaw-mem0 from npm (the package declares an
# install.npmSpec) before the gateway can serve chat. That fetch is a dominant chunk of cold-start
# time and silently drifts the runtime off the version pinned above.
#
# Being on plugins.load.paths satisfies config validation but does NOT register the plugin — the
# registry is what the doctor checks — hence this separate install. It is fully offline (local
# directory source; verified with `docker run --network none`) and must run AFTER the extension
# prune above so the registry snapshot matches the final image. mem0 stays on load.paths too, so
# config validation keeps working even if this registry ever goes stale.
#
# `--link` registers the directory we already vendored instead of copying it under
# ~/.openclaw/npm/projects. Without it the runtime sees the same plugin id at two different paths
# and warns "duplicate plugin id … global plugin will be overridden by config plugin" — once per
# agent, so a ten-agent fleet opened every boot with a ten-line wall of the same warning.
#
# The installer also writes a stub openclaw.json (it records the memory slot for itself) and an
# audit log; drop both — the real per-user config is copied in at boot (see copy_runtime_config in
# openclaw_start), and only state/openclaw.sqlite + extensions/ need to ship.
#
# `--force` is required since 2026.8.x: installing from a local path is outside ClawHub review, so
# the installer now stops with "Install cancelled; rerun with --force after reviewing the source".
# The source here is the npm tarball we unpacked ourselves a few layers up at the pinned version —
# reviewed by us, not third-party input — so confirming it non-interactively is the intended path.
#
# `--accept-capabilities` is required for the same reason: mem0 is a legacy full-trust plugin
# (`openclaw plugins info` reports "Shape: non-capability", "Capability mode: none"), and 2026.8.x
# refuses to install one without explicit consent — "requires capability consent … with
# --accept-capabilities, then retry" — which in a non-interactive build is a hard failure.
RUN runuser -u node -- env HOME=/home/node openclaw plugins install --force --accept-capabilities --link /opt/openclaw-plugins/openclaw-mem0 \
    && rm -f /home/node/.openclaw/openclaw.json \
    && rm -rf /home/node/.openclaw/logs

# WhatsApp channel: the owner links the assistant's own WhatsApp number (QR shown on the SellerClaw
# website) and chats with the supervisor there. Since 2026.10 the channel ships outside the core npm
# package as the official plugin @openclaw/whatsapp; the upstream image includes it only when built
# with OPENCLAW_EXTENSIONS=whatsapp, and ours never was — so `channels.whatsapp` was ignored ("no
# channel plugin is installed or loadable").
#
# Installed the way OpenClaw installs it itself (`openclaw plugins install npm:…`), into the same
# persisted registry as mem0 above, so a volumeless machine boots with it and the doctor never
# fetches it at startup. Two shortcuts were tried on 2026.10.2 and fail at load time: copying the
# npm tarball into the bundled root (/app/dist/extensions) — the bundled loader rejects the npm
# build — and `--link` to a vendored directory — Node's require(esm) races while the gateway is
# loading the plugin SDK. The npm tarball bundles its runtime deps, its baileys already carries
# the audio-decode patch the base image applies to its own copy.
#
# The plugin pins `pluginApi`/`openclawVersion` to its host, so its version is the base image's
# own, read from /app/package.json (OPENCLAW_TAG is `pinned-<sha>` for our from-source builds). A
# host version with no matching plugin release fails the build here, not at runtime. The installer
# also edits openclaw.json (allowlist/entry) — dropped like mem0's: config_generator allow-lists the
# plugin exactly when the WhatsApp channel is rendered.
RUN version="$(node -p 'require("/app/package.json").version')" \
    && runuser -u node -- env HOME=/home/node openclaw plugins install "npm:@openclaw/whatsapp@${version}" --force --accept-capabilities \
    && rm -f /home/node/.openclaw/openclaw.json \
    && rm -rf /home/node/.openclaw/logs

# Our own OpenClaw plugins: the SellerClaw web UI chat delivery channel and web search.
#
# Both go into OpenClaw's BUNDLED plugin root (/app/dist/extensions), not /opt/openclaw-plugins:
# they are parts of the product, not optional extensions, and OpenClaw gates real capabilities on
# `origin === "bundled"`. The one that bites is `api.session.workflow.scheduleSessionTurn` — for a
# non-bundled plugin it is a SILENT no-op (returns undefined, no error, no log), and it is the
# supported way to schedule a turn in a chat session. Also bundled-only: host-owned agent event
# streams (lifecycle/tool/assistant/error/item/plan), trusted tool policies without a `contracts`
# declaration, reserved command ownership, `system.notify`, and native Control UI route placement.
#
# Ownership is node:node to match the sibling bundled extensions. The "config-origin plugins must
# be root-owned" rule now applies only to the vendored third-party mem0 above.
#
# Keep both OUT of plugins.load.paths (see config_generator): a bundled plugin that is also on a
# load path is discovered twice under one id and OpenClaw warns about the duplicate.
#
# Deliberately placed AFTER the mem0 steps above, not before: these directories are edited on
# almost every contributor branch, and Docker invalidates every later layer on the first change
# it sees. With the plugins copied first, a one-line plugin edit re-ran the mem0 npm install and
# the registry pre-build — ~3 minutes of network + CPU per `make up-dev`, for a plugin that had
# not changed. Nothing between here and the base runtime depends on these paths, so the cheap,
# frequently-changing layers belong last.
COPY --chown=node:node sellerclaw-agent/plugins/sellerclaw-ui /app/dist/extensions/sellerclaw-ui
COPY --chown=node:node sellerclaw-agent/plugins/sellerclaw-web-search /app/dist/extensions/sellerclaw-web-search

# KasmVNC server-wide configuration (HTTP mode, no SSL, port 6080).
COPY sellerclaw-agent/runtime/kasmvnc/kasmvnc.yaml /etc/kasmvnc/kasmvnc.yaml

# Runtime scripts and configs.
COPY sellerclaw-agent/runtime/commands/openclaw_diagnostics /usr/lib/python3/dist-packages/openclaw_diagnostics

COPY sellerclaw-agent/runtime/commands/openclaw_start              /usr/local/bin/openclaw_start
COPY sellerclaw-agent/runtime/commands/openclaw_diagnose_startup   /usr/local/bin/openclaw_diagnose_startup
COPY sellerclaw-agent/runtime/commands/fetch_config_bundle         /usr/local/bin/fetch_config_bundle
COPY sellerclaw-agent/runtime/commands/gost_start                  /usr/local/bin/gost_start
COPY sellerclaw-agent/runtime/commands/openclaw_chrome             /usr/local/bin/openclaw_chrome
COPY sellerclaw-agent/runtime/commands/kasmvnc_start               /usr/local/bin/kasmvnc_start
COPY sellerclaw-agent/runtime/commands/openclaw_browser_warm       /usr/local/bin/openclaw_browser_warm
# Safe archive extraction. Agents must use this instead of `unzip` (see the file_storage skill):
# it refuses symlinks, path escapes and decompression bombs while unpacking, not just from the
# zip's (forgeable) table of contents.
COPY sellerclaw-agent/runtime/commands/sellerclaw_unzip            /usr/local/bin/sellerclaw_unzip
# Reads a session message in full from the local transcript. `sessions_history` truncates every
# message at 4000 chars with no way to ask for the rest, which silently eats the tail of any
# subagent report longer than that (see the delegation skill).
COPY sellerclaw-agent/runtime/commands/sellerclaw_read_message     /usr/local/bin/sellerclaw_read_message
COPY sellerclaw-agent/runtime/nginx/openclaw-proxy.conf            /etc/nginx/openclaw-proxy.conf
COPY sellerclaw-agent/runtime/healthchecks/openclaw_tcp_check      /usr/local/bin/openclaw_tcp_check
COPY sellerclaw-agent/runtime/supervisord.conf                     /etc/supervisor/conf.d/openclaw.conf

RUN chmod +x \
    /usr/local/bin/openclaw_start \
    /usr/local/bin/openclaw_diagnose_startup \
    /usr/local/bin/fetch_config_bundle \
    /usr/local/bin/gost_start \
    /usr/local/bin/openclaw_chrome \
    /usr/local/bin/kasmvnc_start \
    /usr/local/bin/openclaw_browser_warm \
    /usr/local/bin/sellerclaw_unzip \
    /usr/local/bin/sellerclaw_read_message \
    /usr/local/bin/openclaw_tcp_check

EXPOSE 7788 6080 6081 8001

CMD ["supervisord", "-n", "-c", "/etc/supervisor/conf.d/openclaw.conf"]


# ---- Staging: SellerClaw agent API + OpenClaw runtime in one image ----
FROM base AS staging

# Agent self-reported version (sent to sellerclaw on connect/ping).
# Computed from `git describe --tags` by setup.sh / Makefile / CI and forwarded
# here as a build-arg; baked into ENV so the image carries its own version
# even when started via plain `docker run` without an env-file.
ARG SELLERCLAW_AGENT_VERSION=0.0.0+unknown
ENV SELLERCLAW_AGENT_VERSION=${SELLERCLAW_AGENT_VERSION}

# Underlying OpenClaw runtime version (the base image tag). Re-declare the
# pre-FROM build-arg so this stage can bake it into ENV; reported to sellerclaw
# on every ping and surfaced in the agent-info UI.
ARG OPENCLAW_TAG
ENV OPENCLAW_VERSION=${OPENCLAW_TAG}

COPY --from=ghcr.io/astral-sh/uv:0.9.18 /uv /usr/local/bin/uv
COPY sellerclaw-agent/pyproject.toml sellerclaw-agent/uv.lock /tmp/proj/
# Debian bookworm Python is PEP 668 "externally managed"; allow system install in this image only.
# Resolve the server-runtime dependency set from uv.lock (single source of truth: pyproject.toml),
# then install it system-wide. No editable project, no dev deps, only the `server` extra. This still
# pulls the core deps (incl. rich/questionary, needed by the CLI entry point) — a few MB the API
# server itself does not import; kept for a single, simple dependency set over a leaner image.
RUN cd /tmp/proj \
    && UV_BREAK_SYSTEM_PACKAGES=1 uv export \
        --frozen --no-dev --no-emit-project --extra server --no-hashes \
        -o /tmp/requirements.txt \
    && UV_BREAK_SYSTEM_PACKAGES=1 uv pip install --system --no-cache -r /tmp/requirements.txt \
    && rm -rf /tmp/proj /tmp/requirements.txt

# Edge-side Python CLIs (e.g. sellerclaw-cli) the OpenClaw agent invokes via exec-tool;
# version pins live in runtime/edge-requirements.txt (kept in lockstep with the cloud
# SELLERCLAW_CLI_VERSION). Installed AFTER the server-deps step above so the pinned CLI is the
# LAST writer and survives into the shipped image: the server-deps resolve from uv.lock, and a
# stray sellerclaw-cli pin there silently clobbered this edge pin in an earlier layer (how the
# 0.53.0/0.54.0 images shipped CLI 0.23.0). The build then FAILS unless the `sellerclaw` on PATH
# equals the pin, so a downgrade in the shipped stage is loud at build time, not silent at runtime.
# (uv is already on PATH from the server-deps step; this runs before the local-wheel override
# below, so a contributor's SELLERCLAW_CLI_SOURCE=local wheel still wins.)
#
# Auth for sellerclaw-cli at runtime: SELLERCLAW_API_URL comes from docker-compose/fly env;
# SELLERCLAW_TOKEN is hydrated by openclaw_start from the device-flow token file.
COPY sellerclaw-agent/runtime/edge-requirements.txt /tmp/edge-requirements.txt
RUN UV_BREAK_SYSTEM_PACKAGES=1 uv pip install --system --no-cache -r /tmp/edge-requirements.txt \
    && pinned_cli="$(grep '^sellerclaw-cli' /tmp/edge-requirements.txt | sed 's/.*==//' | tr -d '[:space:]')" \
    && installed_cli="$(sellerclaw --version | tr -d '[:space:]')" \
    && if [ "$pinned_cli" != "$installed_cli" ]; then \
         echo "FATAL: sellerclaw-cli pinned ${pinned_cli} but installed ${installed_cli}" >&2; \
         exit 1; \
       fi \
    && rm -f /tmp/edge-requirements.txt

# Developer-only sellerclaw-cli override.
#
# Default (SELLERCLAW_CLI_SOURCE=pypi): the edge `sellerclaw` command and the
# `sellerclaw_cli` library come from PyPI, exactly as in production / CI — this
# block is a no-op. This is the path users and the GHCR build always take.
#
# When a contributor sets SELLERCLAW_CLI_SOURCE=local (driven by the Makefile +
# gitignored dev.env), a wheel built from their local sellerclaw-cli checkout is
# staged into runtime/.local-wheels/ and reinstalled system-wide here — AFTER the
# server-deps install above, so the local build wins over whatever uv.lock pinned.
# The directory is committed empty (.gitkeep) so the COPY always succeeds, and CI
# never sets the arg, so the wheel (if any) is ignored.
ARG SELLERCLAW_CLI_SOURCE=pypi
COPY sellerclaw-agent/runtime/.local-wheels/ /tmp/local-wheels/
RUN if [ "$SELLERCLAW_CLI_SOURCE" = "local" ]; then \
        wheel="$(ls /tmp/local-wheels/*.whl 2>/dev/null | head -n1)"; \
        if [ -z "$wheel" ]; then \
            echo "SELLERCLAW_CLI_SOURCE=local but no wheel in runtime/.local-wheels/ (run 'make' which stages it from dev.env)" >&2; \
            exit 1; \
        fi; \
        echo "Overriding sellerclaw-cli with local wheel: $wheel"; \
        UV_BREAK_SYSTEM_PACKAGES=1 uv pip install --system --no-cache --reinstall-package sellerclaw-cli "$wheel"; \
    fi \
    && rm -rf /tmp/local-wheels

COPY sellerclaw-agent/sellerclaw_agent/ /app/sellerclaw_agent/

ENV OPENCLAW_BUNDLE_VOLUME_PATH=/opt/config-bundle
ENV SELLERCLAW_EDGE_PING=1
ENV OPENCLAW_GATEWAY_HTTP_BASE=http://127.0.0.1:7789
# Same value the server already defaults to, made explicit so the image describes its own
# layout: the one-command install runs the CLI inside this container (`docker exec`), and the
# CLI resolves the secrets/token directory from this variable. Without it the CLI would fall
# back to "next to the package" (/app/data), create a second secrets.json and 401 on every
# control-plane call.
ENV SELLERCLAW_DATA_DIR=/data

# The owner's own Claude plan (``sellerclaw-agent connect claude``). Claude Code is Anthropic's
# program and is NOT baked into this public image: ``connect claude`` installs it with Anthropic's
# official installer under /data/ai-subscription, so `sellerclaw-agent update` keeps it and the
# owner's sign-in. Its config (the sign-in, session history) lives on the volume as well, and it
# never updates itself — the version is pinned in sellerclaw_agent/subscription/claude_cli.py.
ENV CLAUDE_CONFIG_DIR=/data/ai-subscription/claude
ENV DISABLE_AUTOUPDATER=1

RUN chown -R node:node /app/sellerclaw_agent

# ``claude`` on PATH, as OpenClaw's Claude CLI backend finds it: a shim that runs the real binary
# from the volume untouched and notes the plan's usage limits it reports
# (sellerclaw_agent/subscription/claude_wrapper.py).
#
# ~/.claude points at CLAUDE_CONFIG_DIR: OpenClaw looks for Claude Code's conversation transcripts
# under $HOME/.claude/projects only (it ignores CLAUDE_CONFIG_DIR, OpenClaw 2026.11.2). Without the
# transcript it treats each conversation as living in its one Claude process and refuses to restart
# it, so a specialist's result could not be handed back to the main agent ("Managed CLI live session
# is no longer reusable") and the main agent could not read a specialist's history.
RUN install -d -o node -g node /home/node/.local/bin \
    && printf '#!/bin/sh\nexec python3 /app/sellerclaw_agent/subscription/claude_wrapper.py "$@"\n' \
        > /home/node/.local/bin/claude \
    && chown node:node /home/node/.local/bin/claude \
    && chmod 755 /home/node/.local/bin/claude \
    && ln -s /data/ai-subscription/claude /home/node/.claude \
    && chown -h node:node /home/node/.claude

COPY sellerclaw-agent/runtime/supervisord-staging.conf /etc/supervisor/conf.d/openclaw.conf

COPY sellerclaw-agent/runtime/entrypoint-staging.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh

# Override the openclaw base image healthcheck (which probes port 18789 that we do
# not run): check the FastAPI control plane that /entrypoint.sh brings up on 8001.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8001/health || exit 1

ENTRYPOINT ["/entrypoint.sh"]
