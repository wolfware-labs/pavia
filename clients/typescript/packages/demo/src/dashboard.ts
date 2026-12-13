import { StatusCode, StatusError } from "@pavia/client";
import { DashboardClient } from "./contract.js";
import { dropOldest } from "./list.js";
import { openPanel, part, showResult } from "./panel.js";

const MAX_BARS = 40;

function drawBar(bars: HTMLElement, value: number): void {
  const bar = document.createElement("span");
  bar.style.height = `${value}%`;
  bars.append(bar);
  bars.setAttribute("aria-label", `Latest reading: ${value}`);
  dropOldest(bars, MAX_BARS);
}

/**
 * The server stream: Start opens `dashboard/readings` and draws a bar for each reading; Stop aborts the call's
 * signal, which sends CANCEL.
 */
export async function mountDashboard(section: HTMLElement): Promise<void> {
  const start = part(section, "[name=start]", HTMLButtonElement);
  const stop = part(section, "[name=stop]", HTMLButtonElement);
  const bars = part(section, "[data-bars]");
  const connection = await openPanel(section);
  if (connection === undefined) return;
  const dashboard = new DashboardClient(connection);
  stop.disabled = true;
  let reading: AbortController | undefined;
  start.addEventListener("click", async () => {
    const stopping = new AbortController();
    reading = stopping;
    start.disabled = true;
    stop.disabled = false;
    bars.replaceChildren();
    showResult(section, "Receiving readings.");
    try {
      for await (const { value } of dashboard.readings({ signal: stopping.signal })) drawBar(bars, value);
      showResult(section, "The server ended the stream.");
    } catch (error) {
      if (!(error instanceof StatusError)) throw error;
      showResult(
        section,
        error.code === StatusCode.CANCELLED
          ? "Stopped: the page sent CANCEL, which the server answers with ERROR CANCELLED (see the frames)"
          : error.message,
      );
    } finally {
      reading = undefined;
      start.disabled = false;
      stop.disabled = true;
    }
  });
  stop.addEventListener("click", () => {
    stop.disabled = true;
    reading?.abort();
  });
}
