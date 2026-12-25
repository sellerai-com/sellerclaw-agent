import type { ScwUiAccount } from "./send.js";

/**
 * Notes to the agent server for the owner's list of events in the SellerClaw program
 * (``sellerclaw_agent/server/event_feed.py``): the few moments only this plugin sees.
 *
 * No message text goes in. A note is sent and forgotten: nothing here waits for it, and one that
 * does not arrive is a missing line in a list.
 */
export type AgentServerNote =
  | { kind: "task_started"; job_id: string; name?: string }
  | { kind: "task_finished"; job_id: string; name?: string; status?: string; seconds?: number }
  /** A message waits because OpenClaw is reloading a plugin, e.g. ``whatsapp``. */
  | { kind: "message_waits"; channel?: string }
  | { kind: "message_through" }
  /** OpenClaw did not take the message at all. */
  | { kind: "message_refused" };

const NOTE_TIMEOUT_MS = 2_000;

export function tellAgentServer(
  account: Pick<ScwUiAccount, "localAgentBaseUrl" | "internalWebhookSecret"> | null,
  note: AgentServerNote,
): void {
  if (!account) return;
  void (async () => {
    await fetch(`${account.localAgentBaseUrl.replace(/\/$/, "")}/internal/openclaw/notes`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: `Bearer ${account.internalWebhookSecret}`,
      },
      body: JSON.stringify(note),
      signal: AbortSignal.timeout(NOTE_TIMEOUT_MS),
    });
  })().catch(() => undefined);
}
