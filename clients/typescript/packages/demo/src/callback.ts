import { type CallContext, StatusError } from "@pavia/client";
import { CallbackClient, registerCallbackHandlers } from "./contract.js";
import { openPanel, part, showResult } from "./panel.js";

const SENT = "The server called you, then sent you a notification.";
const NOTHING_SENT = "The server called you. You did not say yes, so it sent nothing.";

/**
 * The server calls and notifications: Call me sends `callback/request`. The server calls back with
 * `callback/confirm`, which the page answers with Yes or No, and on Yes sends `callback/notice`.
 */
export async function mountCallback(section: HTMLElement): Promise<void> {
  const box = part(section, "[data-confirm]");
  const yes = part(box, "[name=yes]");
  const no = part(box, "[name=no]");
  const notice = part(section, "[data-notice]");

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

  const showNotice = (text: string): void => {
    notice.textContent = `Notification from the server: ${text}`;
  };

  const connection = await openPanel(section, { handlers: registerCallbackHandlers({ confirm, notice: showNotice }) });
  if (connection === undefined) return;
  const callback = new CallbackClient(connection);
  const callMe = part(section, "button[name=call-me]", HTMLButtonElement);
  callMe.addEventListener("click", async () => {
    callMe.disabled = true;
    notice.textContent = "";
    try {
      showResult(section, (await callback.request()) ? SENT : NOTHING_SENT);
    } catch (error) {
      if (!(error instanceof StatusError)) throw error;
      showResult(section, error.message);
    } finally {
      callMe.disabled = false;
    }
  });
}
