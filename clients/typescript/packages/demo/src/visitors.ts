import type { CallContext } from "@pavia/client";
import { registerVisitorsHandlers, VisitorsClient, VisitorsJoinError } from "./contract.js";
import { reason } from "./name-error.js";
import { openPanel, part, showResult } from "./panel.js";

function outcome(told: bigint): string {
  if (told === 0n) return "Joined. Nobody was told.";
  return `Joined. Told ${told} other ${told === 1n ? "visitor" : "visitors"}.`;
}

/**
 * The server calls and notifications: Join calls `visitors/join`. The server may call back with
 * `visitors/confirm`, which the page answers with Yes or No, and send `visitors/joined` to the other tabs.
 */
export async function mountVisitors(section: HTMLElement): Promise<void> {
  const box = part(section, "[data-confirm]");
  const notices = part(section, "[data-notices]");
  const yes = part(box, "[name=yes]");
  const no = part(box, "[name=no]");

  function confirm(question: string, { signal }: CallContext): Promise<boolean> {
    return new Promise((resolve) => {
      const answered = new AbortController();
      const answer = (given: boolean) => {
        answered.abort();
        box.hidden = true;
        resolve(given);
      };
      part(box, "[data-question]").textContent = question;
      box.hidden = false;
      yes.addEventListener("click", () => answer(true), { signal: answered.signal });
      no.addEventListener("click", () => answer(false), { signal: answered.signal });
      signal.addEventListener("abort", () => answer(false), { once: true, signal: answered.signal });
      if (signal.aborted) answer(false);
    });
  }

  function joined(name: string): void {
    const notice = document.createElement("li");
    notice.textContent = `${name} joined`;
    notices.append(notice);
    notice.scrollIntoView({ block: "nearest" });
  }

  const handlers = registerVisitorsHandlers({ confirm, joined, ping: () => undefined });
  const connection = await openPanel(section, { handlers });
  if (connection === undefined) return;
  const visitors = new VisitorsClient(connection);
  const name = part(section, "input", HTMLInputElement);
  const join = part(section, "form button", HTMLButtonElement);
  part(section, "form", HTMLFormElement).addEventListener("submit", async (event) => {
    event.preventDefault();
    join.disabled = true;
    try {
      showResult(section, outcome(await visitors.join(name.value)));
    } catch (error) {
      if (!(error instanceof VisitorsJoinError)) throw error;
      showResult(section, reason(error));
    } finally {
      join.disabled = false;
    }
  });
}
