import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { logDelivery } from "./log.js";

/**
 * Keeps the agent reachable while its specialists work.
 *
 * ``sessions_spawn`` with ``collect: true`` starts a specialist that never reports back by itself:
 * the run that spawned it has to fetch the result with ``agents_wait``. That call holds the run
 * open for up to ten minutes at a time, and a message the owner sends meanwhile only reaches the
 * agent at its next step — after the wait. Measured on 2026.12.13: a one-line question waited
 * 9 min 38 s for its answer; with a plain spawn the same question took 8 s.
 *
 * In a conversation there is no need to hold on: a plain spawn reports back on its own, as a new
 * turn of the same session. So the call goes through with ``collect`` switched off. Done here and
 * not only in the instructions, because the model reaches for ``collect`` whenever the owner asks
 * for "one reply with everything", and the engine's own tool description recommends it for that.
 *
 * Background sessions keep it: a scheduled run or a cloud errand ends with its final text, so
 * nothing would be left to receive a late report, and nobody writes to it while it waits. The same
 * holds for a specialist that spawns helpers of its own.
 */

const SPAWN_TOOL_NAME = "sessions_spawn";

/** Sessions nobody writes to: one scheduled run or cloud errand, or a specialist's own session. */
const BACKGROUND_SESSION_RE = /^agent:[^:]+:(?:cron|hook|subagent):/i;

/** A run the owner is not in a conversation with: a scheduled task's, or a cloud errand's. */
const UNATTENDED_RUN_RE = /^agent:[^:]+:(?:cron|hook):/i;

/** Parameters the engine refuses without ``collect: true``. */
const COLLECT_ONLY_PARAMS = ["outputSchema", "groupId"] as const;

interface BeforeToolCallEvent {
  toolName?: unknown;
  params?: unknown;
}

interface HookContext {
  sessionKey?: unknown;
}

function asString(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

/** Whether a person can write into this session: our chat, Telegram, WhatsApp. */
export function isConversationSessionKey(sessionKey: string): boolean {
  return /^agent:[^:]+:/i.test(sessionKey) && !BACKGROUND_SESSION_RE.test(sessionKey);
}

/** Whether a session is one scheduled run or one cloud errand. The engine keeps both as cron runs. */
export function isUnattendedRunSessionKey(sessionKey: string): boolean {
  return UNATTENDED_RUN_RE.test(sessionKey);
}

/**
 * The adjusted parameters of a ``sessions_spawn`` call made in a conversation, or ``undefined``
 * when there is nothing to change.
 *
 * The engine lays the returned parameters over the original ones, so a key left out here would
 * stay as the model wrote it: everything to be switched off is named and given a value.
 */
export function conversationSpawnParams(
  event: BeforeToolCallEvent,
  ctx?: HookContext,
): { params: Record<string, unknown> } | undefined {
  if (asString(event?.toolName) !== SPAWN_TOOL_NAME) return undefined;
  if (!isConversationSessionKey(asString(ctx?.sessionKey))) return undefined;
  const params = event?.params;
  if (params === null || typeof params !== "object" || Array.isArray(params)) return undefined;
  const given = params as Record<string, unknown>;
  if (given.collect !== true) return undefined;
  const adjusted: Record<string, unknown> = { ...given, collect: false };
  for (const key of COLLECT_ONLY_PARAMS) {
    if (Object.hasOwn(given, key)) adjusted[key] = undefined;
  }
  return { params: adjusted };
}

export function registerConversationSpawn(api: OpenClawPluginApi): void {
  if (typeof api.on !== "function") return;
  api.on("before_tool_call", (event: BeforeToolCallEvent, ctx?: HookContext) => {
    const adjusted = conversationSpawnParams(event, ctx);
    if (adjusted) {
      logDelivery(
        api,
        `sessions_spawn collect switched off: the owner can write here ` +
          `session_key=${asString(ctx?.sessionKey)}`,
      );
    }
    return adjusted;
  });
}
