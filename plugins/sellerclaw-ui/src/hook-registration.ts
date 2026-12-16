import type { OpenClawPluginApi } from "openclaw/plugin-sdk/core";

import { registerBackgroundHandinRelay } from "./background-handin.js";
import { registerCompletionDeliveryGuard } from "./completion-delivery.js";
import { registerCompletionTurnHandinReport } from "./completion-turn-handin.js";
import { registerConversationNotes } from "./conversation-notes.js";
import { registerConversationSpawn } from "./conversation-spawn.js";
import { registerCronSyncHooks } from "./cron-sync.js";
import { registerGoalBrief } from "./goal-brief.js";
import { logWarn } from "./log.js";
import { registerOwnerNoteGuard } from "./owner-note-guard.js";
import { registerReasoningRelay } from "./reasoning-relay.js";
import { getSharedState } from "./shared-state.js";
import { registerRunOutcomeTracker } from "./run-outcome.js";
import { registerSessionEnv } from "./session-env.js";
import { registerSubscriptionGate } from "./subscription-gate.js";
import { registerLiveThinkingStream } from "./thinking-stream.js";
import { registerYieldGuard } from "./yield-guard.js";

/**
 * Registers the plugin's lifecycle hooks on EVERY plugin-registry pass, not just the "full" one.
 *
 * OpenClaw 2026.8 rebuilds and re-activates plugin registries repeatedly — once at gateway
 * startup and again around embedded agent runs (registration mode "discovery"). Each activation
 * REPLACES the global hook registry (`initializeGlobalHookRunner`: "called on every plugin
 * registry activation"), and the `defineChannelPluginEntry` contract invokes `registerFull` only
 * in "full" mode. Hooks registered there therefore existed only in the first registry and were
 * wiped by the very next activation — which is how the completion-delivery guard and the
 * run-outcome tracker ran zero times on 2026.8.1-beta.2 while every check of the code said they
 * were wired. Plain (non-entry-contract) plugins like openclaw-mem0 survive because their
 * `register()` re-registers hooks on every pass; this module makes our channel entry do the same.
 *
 * `api.on` is present in the "full", "discovery" and "tool-discovery" modes and absent in
 * metadata-only passes — those are skipped silently. Each pass hands a fresh `api` bound to the
 * fresh registry; the WeakSet only guards against the same `api` being offered twice.
 *
 * The live thinking subscription rides along for the same reason: agent-event subscriptions live
 * in the plugin registry too, and the event bridge is re-pointed at whichever registry is active
 * (`syncPluginAgentEventBridge`), so one registered in the first pass would stop being dispatched
 * to. Its id is unique per registry, which is exactly what re-registering per pass needs.
 */

/**
 * APIs already given our hooks, and the pass counter behind the liveness line.
 *
 * Both live in a process-wide slot because the plugin module is re-evaluated on every registry
 * pass (see `shared-state.ts`) — a module-level counter would reset to zero each time and report
 * "pass #1" forever, hiding the very re-registration this module exists to make visible.
 */
const seenApis = getSharedState("hook-registration:seen-apis", () => new WeakSet<object>());
const passCounter = getSharedState("hook-registration:pass-counter", () => ({ value: 0 }));

export function registerLifecycleHooks(api: OpenClawPluginApi): void {
  if (typeof (api as { on?: unknown }).on !== "function") {
    return;
  }
  if (seenApis.has(api)) {
    return;
  }
  seenApis.add(api);
  passCounter.value += 1;
  // Warn level on purpose: the bundle ships `logging.level: "warn"`, and this line is the
  // liveness signal — its absence from a session's logs is how the next silent death gets seen.
  logWarn(api, `sellerclaw-ui: lifecycle hooks registered (pass #${passCounter.value})`);
  registerOwnerNoteGuard(api);
  registerCompletionDeliveryGuard(api);
  registerRunOutcomeTracker(api);
  registerReasoningRelay(api);
  registerLiveThinkingStream(api);
  registerSessionEnv(api);
  registerYieldGuard(api);
  registerConversationSpawn(api);
  registerConversationNotes(api);
  registerBackgroundHandinRelay(api);
  registerCompletionTurnHandinReport(api);
  registerCronSyncHooks(api);
  registerGoalBrief(api);
  registerSubscriptionGate(api);
}

type RegistrableEntry = { register: (api: OpenClawPluginApi) => void };

/** Wraps a channel entry so lifecycle hooks ride along with every `register()` pass. */
export function withPerPassHooks<T extends RegistrableEntry>(entry: T): T {
  const base = entry.register.bind(entry);
  entry.register = (api: OpenClawPluginApi) => {
    base(api);
    registerLifecycleHooks(api);
  };
  return entry;
}

/** Test-only: reset the pass counter. Seen APIs need no reset — tests use fresh api objects. */
export function __resetHookRegistrationState(): void {
  passCounter.value = 0;
}
