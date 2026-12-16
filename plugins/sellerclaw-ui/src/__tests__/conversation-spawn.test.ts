import { describe, expect, it, vi } from "vitest";

import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { conversationSpawnParams, registerConversationSpawn } from "../conversation-spawn.js";

const CHAT = "agent:supervisor:sellerclaw-ui:direct:48729abf-b759-46bf-8802-6768891edc7e";
const TASK = { agentId: "scout", task: "Name one rising garden product" };

function spawn(params: unknown, sessionKey: string | undefined = CHAT) {
  return conversationSpawnParams({ toolName: "sessions_spawn", params }, { sessionKey });
}

describe("conversationSpawnParams", () => {
  it.each([
    ["our chat", CHAT],
    ["Telegram", "agent:supervisor:telegram:direct:123456"],
    ["WhatsApp", "agent:supervisor:whatsapp:direct:+15551234567"],
  ])("switches collect off in %s", (_label, sessionKey) => {
    expect(spawn({ ...TASK, collect: true }, sessionKey)).toEqual({
      params: { ...TASK, collect: false },
    });
  });

  it("names collect instead of dropping it: the engine lays the result over the original", () => {
    const adjusted = spawn({ ...TASK, collect: true })!.params;
    expect({ ...TASK, collect: true, ...adjusted }).toEqual({ ...TASK, collect: false });
  });

  it("clears the parameters the engine refuses without collect", () => {
    const original = { ...TASK, collect: true, outputSchema: { type: "object" }, groupId: "g1" };
    const merged = { ...original, ...spawn(original)!.params };
    expect(merged.outputSchema).toBeUndefined();
    expect(merged.groupId).toBeUndefined();
    expect(merged).toMatchObject({ ...TASK, collect: false });
  });

  it.each([
    ["a scheduled run", "agent:supervisor:cron:job-1:run:run-1"],
    ["a cloud errand", "agent:supervisor:hook:errand-1"],
    ["a specialist's own session", "agent:scout:subagent:2e918949-bc50-49da-a07a-6ce48bf54787"],
    ["an unknown session", ""],
  ])("leaves collect on in %s", (_label, sessionKey) => {
    expect(spawn({ ...TASK, collect: true }, sessionKey)).toBeUndefined();
  });

  it.each([
    ["a plain spawn", "sessions_spawn", TASK],
    ["a spawn with collect already off", "sessions_spawn", { ...TASK, collect: false }],
    ["another tool", "exec", { collect: true }],
    ["a call without parameters", "sessions_spawn", undefined],
  ])("changes nothing for %s", (_label, toolName, params) => {
    expect(conversationSpawnParams({ toolName, params }, { sessionKey: CHAT })).toBeUndefined();
  });
});

describe("registerConversationSpawn", () => {
  it("answers the hook and leaves a line in the delivery log", () => {
    const handlers: Array<(event: unknown, ctx?: unknown) => unknown> = [];
    const warn = vi.fn();
    const api = {
      logger: { info: vi.fn(), warn, error: vi.fn() },
      on: (name: string, handler: (event: unknown, ctx?: unknown) => unknown) => {
        if (name === "before_tool_call") handlers.push(handler);
      },
    } as unknown as OpenClawPluginApi;

    registerConversationSpawn(api);

    expect(
      handlers[0]!(
        { toolName: "sessions_spawn", params: { ...TASK, collect: true } },
        { sessionKey: CHAT },
      ),
    ).toEqual({ params: { ...TASK, collect: false } });
    expect(warn.mock.calls.map((c) => String(c[0])).join("\n")).toContain(
      `sessions_spawn collect switched off`,
    );
  });

  it("does nothing on a registry pass that offers no hooks", () => {
    expect(() => registerConversationSpawn({} as OpenClawPluginApi)).not.toThrow();
  });
});
