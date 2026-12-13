import { StatusError } from "@pavia/client";
import { ChatClient } from "./contract.js";
import { Lines } from "./lines.js";
import { showList } from "./list.js";
import { openPanel, part, showResult } from "./panel.js";
import { RoundTrips } from "./wire-tap.js";

/**
 * The bidirectional stream: each submitted line is pushed into one `chat/echo` call and comes back on it, with the
 * wire time the tap measured from the sent ITEM to the received one.
 */
export async function mountChat(section: HTMLElement): Promise<void> {
  const trips = new RoundTrips();
  const wireTimes: number[] = [];
  const connection = await openPanel(section, {}, (frame) => {
    const wireTime = trips.observe(frame);
    if (wireTime !== undefined) wireTimes.push(wireTime);
  });
  if (connection === undefined) return;
  const chat = new ChatClient(connection);
  const message = part(section, "input", HTMLInputElement);
  const addLine = showList(part(section, "[data-lines]"));
  let open: Lines | undefined;

  async function converse(lines: Lines): Promise<void> {
    try {
      for await (const echoed of chat.echo(lines)) {
        const wireTime = wireTimes.shift();
        addLine(wireTime === undefined ? `Server: ${echoed}` : `Server: ${echoed} (${wireTime.toFixed(1)} ms)`);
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
      wireTimes.length = 0;
      showResult(section, "The echo call is open.");
      void converse(open);
    }
    addLine(`You: ${message.value}`);
    open.push(message.value);
    message.value = "";
  });
}
