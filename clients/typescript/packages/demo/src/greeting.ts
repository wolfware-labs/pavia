import { GreetingClient, GreetingHelloError } from "./contract.js";
import { openPanel, part, showResult } from "./panel.js";

/** What to tell the person when the server refuses a name, from the typed detail of its error. */
export function reason(error: GreetingHelloError): string {
  const detail = error.detail;
  switch (detail?.kind) {
    case "Empty":
      return "Type a name first: the name is empty.";
    case "TooLong":
      return `That name is too long: at most ${detail.value.max} characters.`;
    default:
      return error.message;
  }
}

/** The unary call: send a name to `greeting/hello` and show the answer or the reason it was refused. */
export async function mountGreeting(section: HTMLElement): Promise<void> {
  const connection = await openPanel(section);
  if (connection === undefined) return;
  const greeting = new GreetingClient(connection);
  const name = part<HTMLInputElement>(section, "input");
  part<HTMLFormElement>(section, "form").addEventListener("submit", async (event) => {
    event.preventDefault();
    try {
      showResult(section, await greeting.hello(name.value));
    } catch (error) {
      if (!(error instanceof GreetingHelloError)) throw error;
      showResult(section, reason(error));
    }
  });
}
