import { describe, expect, it, vi } from "vitest";

import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import {
  NOTE_BELONGS_IN_FINAL_TEXT,
  ownerNoteDecision,
  registerOwnerNoteGuard,
} from "../owner-note-guard.js";

const SCHEDULED = "agent:supervisor:cron:2e918949-bc50-49da-a07a-6ce48bf54787:run:r1";
const CHAT = "agent:supervisor:sellerclaw-ui:direct:48729abf-b759-46bf-8802-6768891edc7e";
const BLOCKED = { block: true, blockReason: NOTE_BELONGS_IN_FINAL_TEXT };

function send(message: string, sessionKey = SCHEDULED, toolName = "message") {
  return ownerNoteDecision(
    { toolName, params: { action: "send", final: true, message } },
    { sessionKey },
  );
}

describe("ownerNoteDecision", () => {
  it.each([
    ["the first line", "[tell-owner] Two orders wait for you."],
    ["bold and capitals", "**[Tell-Owner]** Two orders wait for you."],
    ["a later line", "## Orders\nAll read.\n\n- [tell-owner] Two orders wait for you."],
  ])("blocks a send with the marker on %s", (_label, text) => {
    expect(send(text)).toEqual(BLOCKED);
  });

  it("blocks the other sending tool as well", () => {
    expect(send("[tell-owner] Two orders.", SCHEDULED, "conversations_send")).toEqual(BLOCKED);
  });

  it.each([
    ["an errand's ordinary send", "Your refund went through.", SCHEDULED, "message"],
    ["a marker only spoken about", "I left out the [tell-owner] line.", SCHEDULED, "message"],
    ["a live chat", "[tell-owner] Two orders.", CHAT, "message"],
    ["another tool", "[tell-owner] Two orders.", SCHEDULED, "exec"],
  ])("lets %s through", (_label, text, sessionKey, toolName) => {
    expect(send(text, sessionKey, toolName)).toBeUndefined();
  });

  it("registers on before_tool_call and answers through it", () => {
    const handlers: Array<(event: unknown, ctx?: unknown) => unknown> = [];
    const api = {
      logger: { info: vi.fn(), warn: vi.fn(), error: vi.fn() },
      on: (_name: string, handler: (event: unknown, ctx?: unknown) => unknown) =>
        handlers.push(handler),
    } as unknown as OpenClawPluginApi;
    registerOwnerNoteGuard(api);
    expect(
      handlers[0]!(
        { toolName: "message", params: { message: "[tell-owner] Two orders." } },
        { sessionKey: SCHEDULED },
      ),
    ).toEqual(BLOCKED);
  });
});
