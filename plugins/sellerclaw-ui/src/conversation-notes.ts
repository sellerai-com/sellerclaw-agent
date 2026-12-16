import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

/**
 * Names the conversation a "for this chat only" note belongs to.
 *
 * ``memory_add`` with ``longTerm: false`` stores a note for the current conversation alone. The memory
 * plugin tells the cloud which one by a session key it keeps in a single variable for the whole
 * process, set whenever some conversation's turn begins: with two chats at work the note is filed
 * under whichever started last, and a scheduled run files it under the last chat the owner used. The
 * tool hook knows the session the call really came from, so it writes the key into the note's
 * metadata, which the plugin passes on untouched; the cloud trusts that one
 * (``views_mem0_api.py``) and takes it out before storing.
 */

/** Metadata key the cloud reads the conversation from. */
export const CONVERSATION_META_KEY = "conversation";

const MEMORY_ADD_TOOL = "memory_add";

interface BeforeToolCallEvent {
  toolName?: unknown;
  params?: unknown;
}

interface HookContext {
  sessionKey?: unknown;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

export function conversationNoteParams(
  event: BeforeToolCallEvent,
  ctx?: HookContext,
): { params: Record<string, unknown> } | undefined {
  if (typeof event?.toolName !== "string" || event.toolName.trim() !== MEMORY_ADD_TOOL) {
    return undefined;
  }
  const sessionKey = typeof ctx?.sessionKey === "string" ? ctx.sessionKey.trim() : "";
  const params = asRecord(event?.params);
  if (!sessionKey || !params || params.longTerm !== false) return undefined;
  const metadata = { ...asRecord(params.metadata), [CONVERSATION_META_KEY]: sessionKey };
  return { params: { ...params, metadata } };
}

export function registerConversationNotes(api: OpenClawPluginApi): void {
  if (typeof api.on !== "function") return;
  api.on("before_tool_call", (event: BeforeToolCallEvent, ctx?: HookContext) =>
    conversationNoteParams(event, ctx),
  );
}
