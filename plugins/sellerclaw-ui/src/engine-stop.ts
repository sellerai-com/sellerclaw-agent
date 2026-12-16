import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { logError } from "./log.js";

/**
 * Longest a stop waits for the engine to confirm. The run is cancelled first and its helpers right
 * after; the rest is bookkeeping. The cloud's listener forwards events one by one, so a stop that
 * never came back would hold up every message behind it.
 */
export const ENGINE_STOP_TIMEOUT_MS = 10_000;

/** What the engine did: ``stopped`` something, found ``nothing`` running, or the call ``failed``. */
export type EngineStopOutcome = "stopped" | "nothing" | "failed";

/**
 * Stop what the agent is doing in one chat, the specialists of that very turn included.
 *
 * Aborting the run alone (``abortAgentHarnessRun``) left the specialists it had started working on:
 * the owner pressed Stop, and their credits went on being spent on an answer nobody would read.
 * ``chat.abort`` is the engine's own Stop: it cancels the chat's run, the messages queued behind it
 * and the helpers that run spawned, and tells the agent on its next turn what was cancelled.
 *
 * Deliberately not ``sessions.abort``: that one cancels everything ever started from the chat and
 * still running — a big team task the owner ordered an hour ago would die with a Stop meant for
 * the reply being written now.
 *
 * Never throws: the caller falls back to aborting the run alone. The engine's entry point is loaded
 * here rather than with the module for the same reason: it pulls a large part of the gateway in, which
 * has no place in the plugin's start, and an engine that renamed it must cost a Stop its specialists,
 * not the whole chat.
 */
export async function stopChatRun(
  api: OpenClawPluginApi,
  sessionKey: string,
): Promise<EngineStopOutcome> {
  try {
    const { dispatchGatewayMethod } = await import("openclaw/plugin-sdk/gateway-method-runtime");
    const response = await dispatchGatewayMethod(
      "chat.abort",
      { sessionKey, userInitiated: true },
      { timeoutMs: ENGINE_STOP_TIMEOUT_MS },
    );
    if (!response?.ok) {
      logError(
        api,
        `sellerclaw-ui: chat.abort refused session_key=${sessionKey}: ` +
          `${response?.error?.message ?? "no reason given"}`,
      );
      return "failed";
    }
    const payload = response.payload as { aborted?: unknown } | undefined;
    return payload?.aborted === true ? "stopped" : "nothing";
  } catch (err) {
    logError(api, `sellerclaw-ui: chat.abort failed session_key=${sessionKey}: ${String(err)}`);
    return "failed";
  }
}
