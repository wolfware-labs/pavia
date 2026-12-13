import { GreetingClient, GreetingHelloError } from "./contract.js";
import { reason } from "./name-error.js";
import { openPanel, part, showResult } from "./panel.js";

/** The unary call: send a name to `greeting/hello` and show the answer or the reason it was refused. */
export async function mountGreeting(section: HTMLElement): Promise<void> {
  const connection = await openPanel(section);
  if (connection === undefined) return;
  const greeting = new GreetingClient(connection);
  const name = part(section, "input", HTMLInputElement);
  part(section, "form", HTMLFormElement).addEventListener("submit", async (event) => {
    event.preventDefault();
    try {
      showResult(section, await greeting.hello(name.value));
    } catch (error) {
      if (!(error instanceof GreetingHelloError)) throw error;
      showResult(section, reason(error));
    }
  });
}
