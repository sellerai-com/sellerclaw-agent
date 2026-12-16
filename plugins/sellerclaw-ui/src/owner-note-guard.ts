import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { isUnattendedRunSessionKey } from "./conversation-spawn.js";
import { logDelivery } from "./log.js";

/**
 * Keeps the marker ``[tell-owner]`` where it works: in the final text of a scheduled run.
 *
 * A scheduled run says what the owner should hear by starting its final text with a line
 * ``[tell-owner] …``; the cloud cuts that line out and writes it into the owner's chat with a link to
 * the result. Put into a ``message`` send, the same line reaches the owner raw, marker and all, and
 * the final text left behind ("the owner has been told") becomes the task's whole result. The
 * instructions say so, and the model still does it now and then (local check, 2026-12-16).
 *
 * Judged by the marker and not by the session: a cloud errand runs in the same kind of session as a
 * scheduled task and is right to write into the owner's chats.
 */

/** What the model reads instead of a send. Covers the errand too, which has no use for the marker. */
export const NOTE_BELONGS_IN_FINAL_TEXT =
  "Not sent: `[tell-owner]` works only as the first line of a scheduled task's final text — inside a " +
  "send the owner would see the marker itself. If a scheduled task started this turn, do not send " +
  "anything: end the turn with that line and the whole result under it, and SellerClaw delivers the " +
  "line to the owner. Otherwise send the message again without the marker.";

const MESSAGING_TOOL_NAMES = new Set(["message", "conversations_send"]);

/** The marker opening a line, whatever list mark or emphasis is around it — as the cloud reads it. */
const NOTE_LINE_RE = /^[ \t>*_`#-]*\[tell-owner\]/im;

/** Where a send carries its words, across the two tools and the names the engine accepts. */
const TEXT_PARAMS = ["message", "text", "content", "caption"] as const;

interface BeforeToolCallEvent {
  toolName?: unknown;
  params?: unknown;
}

interface HookContext {
  sessionKey?: unknown;
}

function asString(value: unknown): string {
  return typeof value === "string" ? value : "";
}

export function ownerNoteDecision(
  event: BeforeToolCallEvent,
  ctx?: HookContext,
): { block: true; blockReason: string } | undefined {
  if (!MESSAGING_TOOL_NAMES.has(asString(event?.toolName).trim())) return undefined;
  if (!isUnattendedRunSessionKey(asString(ctx?.sessionKey).trim())) return undefined;
  const params = event?.params;
  if (params === null || typeof params !== "object") return undefined;
  const given = params as Record<string, unknown>;
  if (!TEXT_PARAMS.some((key) => NOTE_LINE_RE.test(asString(given[key])))) return undefined;
  return { block: true, blockReason: NOTE_BELONGS_IN_FINAL_TEXT };
}

export function registerOwnerNoteGuard(api: OpenClawPluginApi): void {
  if (typeof api.on !== "function") return;
  api.on("before_tool_call", (event: BeforeToolCallEvent, ctx?: HookContext) => {
    const decision = ownerNoteDecision(event, ctx);
    if (decision) {
      logDelivery(
        api,
        `send blocked: [tell-owner] belongs in the final text session_key=${asString(ctx?.sessionKey)}`,
      );
    }
    return decision;
  });
}
