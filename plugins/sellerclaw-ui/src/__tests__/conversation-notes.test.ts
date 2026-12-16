import { describe, expect, it } from "vitest";

import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { conversationNoteParams, registerConversationNotes } from "../conversation-notes.js";

const CHAT = "agent:supervisor:sellerclaw-ui:direct:48729abf-b759-46bf-8802-6768891edc7e";
const NOTE = { facts: ["Answer in Russian in this chat"], category: "rule", longTerm: false };

function add(params: unknown, sessionKey: string = CHAT, toolName = "memory_add") {
  return conversationNoteParams({ toolName, params }, { sessionKey });
}

describe("conversationNoteParams", () => {
  it("names the calling session in a note limited to this conversation", () => {
    expect(add(NOTE)).toEqual({ params: { ...NOTE, metadata: { conversation: CHAT } } });
  });

  it("keeps the metadata the agent attached", () => {
    expect(add({ ...NOTE, metadata: { importance: 0.9 } })?.params.metadata).toEqual({
      importance: 0.9,
      conversation: CHAT,
    });
  });

  it.each([
    ["an ordinary fact", { facts: ["Sells candles"] }, CHAT, "memory_add"],
    ["a fact marked long-term", { facts: ["Sells candles"], longTerm: true }, CHAT, "memory_add"],
    ["another tool", NOTE, CHAT, "memory_search"],
    ["a call with no session", NOTE, "", "memory_add"],
    ["a call without parameters", undefined, CHAT, "memory_add"],
  ])("leaves %s alone", (_label, params, sessionKey, toolName) => {
    expect(add(params, sessionKey, toolName)).toBeUndefined();
  });

  it("registers on before_tool_call", () => {
    const handlers = new Map<string, (event: unknown, ctx?: unknown) => unknown>();
    registerConversationNotes({
      on: (name: string, handler: (event: unknown, ctx?: unknown) => unknown) =>
        handlers.set(name, handler),
    } as unknown as OpenClawPluginApi);
    expect(
      handlers.get("before_tool_call")!({ toolName: "memory_add", params: NOTE }, { sessionKey: CHAT }),
    ).toEqual({ params: { ...NOTE, metadata: { conversation: CHAT } } });
  });
});
