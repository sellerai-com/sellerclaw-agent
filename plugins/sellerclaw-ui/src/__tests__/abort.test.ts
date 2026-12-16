import { beforeEach, describe, expect, it, vi } from "vitest";
import type { IncomingMessage, ServerResponse } from "node:http";

const { resolveSessionMock, abortRunMock, readBodyMock, gatewayMock } = vi.hoisted(() => ({
  gatewayMock: vi.fn(),
  resolveSessionMock: vi.fn(),
  abortRunMock: vi.fn(),
  readBodyMock: vi.fn(),
}));

vi.mock("openclaw/plugin-sdk/agent-harness-runtime", () => ({
  abortAgentHarnessRun: (...args: unknown[]) => abortRunMock(...args),
  resolveActiveEmbeddedRunSessionId: (...args: unknown[]) => resolveSessionMock(...args),
}));

vi.mock("openclaw/plugin-sdk/webhook-ingress", () => ({
  readJsonWebhookBodyOrReject: readBodyMock,
}));

vi.mock("openclaw/plugin-sdk/gateway-method-runtime", () => ({
  dispatchGatewayMethod: (...args: unknown[]) => gatewayMock(...args),
}));

import { ENGINE_STOP_TIMEOUT_MS } from "../engine-stop.js";
import { registerAbortRoute } from "../inbound.js";
import { __resetOwnerTurns, openOwnerTurn } from "../owner-turns.js";
import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

const DEFAULT_CONFIG = {
  channels: {
    "sellerclaw-ui": {
      apiBaseUrl: "https://api.example",
      userId: "user-1",
      agentApiKey: "sca",
      internalWebhookSecret: "secret",
    },
  },
} as Record<string, unknown>;

function buildApi() {
  const registerHttpRoute = vi.fn();
  const api = {
    config: DEFAULT_CONFIG,
    logger: { info: vi.fn(), warn: vi.fn(), error: vi.fn() },
    registerHttpRoute,
  };
  return { api: api as unknown as OpenClawPluginApi, registerHttpRoute };
}

type HandlerFn = (req: IncomingMessage, res: ServerResponse) => Promise<boolean>;

function getHandler(registerHttpRoute: ReturnType<typeof vi.fn>): HandlerFn {
  return registerHttpRoute.mock.calls[0]![0].handler as HandlerFn;
}

function makeReq(headers: Record<string, string> = {}): IncomingMessage {
  return { headers } as unknown as IncomingMessage;
}

function makeRes(): ServerResponse & { body: string } {
  const res = {
    statusCode: 0,
    end: vi.fn((chunk?: string) => {
      (res as unknown as { body: string }).body = chunk ?? "";
    }),
  } as unknown as ServerResponse & { body: string };
  return res;
}

describe("registerAbortRoute", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    __resetOwnerTurns();
    gatewayMock.mockResolvedValue({ ok: true, payload: { ok: true, aborted: true, runIds: ["r1"] } });
  });

  async function stop(): Promise<ServerResponse & { body: string }> {
    readBodyMock.mockResolvedValue({ ok: true, value: { chat_id: "c1", agent_id: "supervisor" } });
    const { api, registerHttpRoute } = buildApi();
    registerAbortRoute(api);
    const res = makeRes();
    expect(await getHandler(registerHttpRoute)(makeReq(), res)).toBe(true);
    expect(res.statusCode).toBe(202);
    return res;
  }

  it("registers HTTP route /api/channels/sellerclaw-ui/abort with gateway auth", () => {
    // Gateway auth happens before the handler (Bearer gateway token); the
    // /api/channels prefix is required for OpenClaw to enforce it.
    const { api, registerHttpRoute } = buildApi();
    registerAbortRoute(api);
    expect(registerHttpRoute).toHaveBeenCalledTimes(1);
    const opts = registerHttpRoute.mock.calls[0]![0] as {
      path: string;
      auth: string;
      gatewayRuntimeScopeSurface?: string;
      handler: unknown;
    };
    expect(opts.path).toBe("/api/channels/sellerclaw-ui/abort");
    expect(opts.auth).toBe("gateway");
    // The engine lets only an operator with full rights stop a run another request started.
    expect(opts.gatewayRuntimeScopeSurface).toBe("trusted-operator");
    expect(typeof opts.handler).toBe("function");
  });

  it("hands the stop to the engine, which cancels the run's specialists too", async () => {
    resolveSessionMock.mockReturnValue("sess-1");

    const res = await stop();

    expect(gatewayMock).toHaveBeenCalledTimes(1);
    expect(gatewayMock).toHaveBeenCalledWith(
      "chat.abort",
      { sessionKey: "agent:supervisor:sellerclaw-ui:direct:c1", userInitiated: true },
      { timeoutMs: ENGINE_STOP_TIMEOUT_MS },
    );
    expect(abortRunMock).not.toHaveBeenCalled();
    expect(JSON.parse(res.body)).toEqual({ ok: true, aborted: true });
  });

  it("stops through the engine before it ends the chat's open turns", async () => {
    // The engine finds the specialists through the run that spawned them: a run our own signal had
    // already ended would leave them working.
    resolveSessionMock.mockReturnValue("sess-1");
    const turn = openOwnerTurn("c1", "q1");
    const seen: Array<{ stopped: boolean; aborted: boolean }> = [];
    gatewayMock.mockImplementation(async () => {
      seen.push({ stopped: turn.stopped, aborted: turn.abort.signal.aborted });
      return { ok: true, payload: { ok: true, aborted: true } };
    });

    await stop();

    expect(seen).toEqual([{ stopped: true, aborted: false }]);
    expect(turn.abort.signal.aborted).toBe(true);
  });

  it.each([
    ["the engine refuses", () => Promise.resolve({ ok: false, error: { message: "unauthorized" } })],
    ["the call throws", () => Promise.reject(new Error("gateway timeout"))],
    ["the engine finds no run", () => Promise.resolve({ ok: true, payload: { aborted: false } })],
  ])("still aborts the run itself when %s", async (_label, answer) => {
    resolveSessionMock.mockReturnValue("sess-1");
    gatewayMock.mockImplementation(answer);
    const turn = openOwnerTurn("c1", "q1");

    const res = await stop();

    expect(abortRunMock).toHaveBeenCalledWith("sess-1");
    expect(turn.abort.signal.aborted).toBe(true);
    expect(JSON.parse(res.body)).toEqual({ ok: true, aborted: true });
  });

  it("is a benign no-op when nothing runs in the chat", async () => {
    resolveSessionMock.mockReturnValue(null);
    gatewayMock.mockResolvedValue({ ok: true, payload: { ok: true, aborted: false, runIds: [] } });

    const res = await stop();

    expect(abortRunMock).not.toHaveBeenCalled();
    expect(JSON.parse(res.body)).toEqual({ ok: true, aborted: false });
  });

  it("returns 400 when chat_id or agent_id is missing", async () => {
    readBodyMock.mockResolvedValue({ ok: true, value: { chat_id: "c1" } });
    const { api, registerHttpRoute } = buildApi();
    registerAbortRoute(api);
    const handler = getHandler(registerHttpRoute);

    const res = makeRes();
    await handler(makeReq(), res);

    expect(res.statusCode).toBe(400);
    expect(abortRunMock).not.toHaveBeenCalled();
  });
});
