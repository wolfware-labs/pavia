import { StatusError } from "@pavia/client";
import { ChatClient } from "./contract.js";
import { showList } from "./frame-log.js";
import { Lines } from "./lines.js";
import { openPanel, part, showResult } from "./panel.js";

/** The bidirectional stream: each submitted line is pushed into one `chat/echo` call and comes back on it. */
export async function mountChat(section: HTMLElement): Promise<void> {
  const connection = await openPanel(section);
  if (connection === undefined) return;
  const chat = new ChatClient(connection);
  const message = part(section, "input", HTMLInputElement);
  const addLine = showList(part(section, "[data-lines]"));
  let open: Lines | undefined;
  const sentAt: number[] = [];

  async function converse(lines: Lines): Promise<void> {
    try {
      for await (const echoed of chat.echo(lines)) {
        const sent = sentAt.shift() ?? performance.now();
        addLine(`Server: ${echoed} (${Math.round(performance.now() - sent)} ms)`);
      }
    } catch (error) {
      if (!(error instanceof StatusError)) throw error;
      showResult(section, `The server ended the call: ${error.message}. Send another line to start a new one.`);
    } finally {
      lines.end();
      if (open === lines) open = undefined;
    }
  }

  part(section, "form", HTMLFormElement).addEventListener("submit", (event) => {
    event.preventDefault();
    if (message.value === "") return;
    if (open === undefined) {
      open = new Lines();
      sentAt.length = 0;
      showResult(section, "The echo call is open.");
      void converse(open);
    }
    sentAt.push(performance.now());
    addLine(`You: ${message.value}`);
    open.push(message.value);
    message.value = "";
  });
}
