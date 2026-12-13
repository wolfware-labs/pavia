import { StatusError } from "@pavia/client";
import { CallbackClient, registerCallbackHandlers } from "./contract.js";
import { openPanel, part, showResult } from "./panel.js";

const SENT = "The server called you, then sent you a notification.";
const NOTHING_SENT = "The server called you. You did not say yes, so it sent nothing.";

/** Whether focus may move into the panel: nothing has it, or it is already inside `panel`. */
function mayMoveFocus(panel: HTMLElement): boolean {
  const focused = document.activeElement;
  return focused === null || focused === document.body || panel.contains(focused);
}

/**
 * Shows `question` in `section` with Yes and No, moves focus to Yes, and resolves to the answer. An abort of `signal`
 * counts as No. The question and the answers are cleared when it resolves.
 */
function ask(section: HTMLElement, question: string, signal: AbortSignal): Promise<boolean> {
  const text = part(section, "[data-question]");
  const answers = part(section, "[data-answers]");
  const yes = part(section, "[name=yes]", HTMLButtonElement);
  const no = part(section, "[name=no]", HTMLButtonElement);
  return new Promise((resolve) => {
    const answered = new AbortController();
    const answer = (given: boolean) => {
      answered.abort();
      text.textContent = "";
      answers.hidden = true;
      resolve(given);
    };
    text.textContent = question;
    answers.hidden = false;
    if (mayMoveFocus(section)) yes.focus();
    yes.addEventListener("click", () => answer(true), { signal: answered.signal });
    no.addEventListener("click", () => answer(false), { signal: answered.signal });
    signal.addEventListener("abort", () => answer(false), { once: true, signal: answered.signal });
    if (signal.aborted) answer(false);
  });
}

/**
 * The server calls and notifications: Call me sends `callback/request`. The server calls back with
 * `callback/confirm`, which the page answers with Yes or No, and on Yes sends `callback/notice`.
 */
export async function mountCallback(section: HTMLElement): Promise<void> {
  const notice = part(section, "[data-notice]");

  const showNotice = (text: string): void => {
    notice.textContent = `Notification from the server: ${text}`;
  };

  const handlers = registerCallbackHandlers({
    confirm: (question, { signal }) => ask(section, question, signal),
    notice: showNotice,
  });
  const connection = await openPanel(section, { handlers });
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
      if (mayMoveFocus(section)) callMe.focus();
    }
  });
}
