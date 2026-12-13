import { StatusError } from "@pavia/client";
import { DashboardClient } from "./contract.js";
import { openPanel, part, showResult } from "./panel.js";

const MAX_BARS = 40;

function drawBar(bars: HTMLElement, value: number): void {
  const bar = document.createElement("span");
  bar.style.height = `${value}%`;
  bars.append(bar);
  while (bars.childElementCount > MAX_BARS) bars.firstElementChild?.remove();
}

/** The server stream: Start opens `dashboard/readings` and draws a bar for each reading; Stop leaves the loop, which cancels the call. */
export async function mountDashboard(section: HTMLElement): Promise<void> {
  const start = part<HTMLButtonElement>(section, "[name=start]");
  const stop = part<HTMLButtonElement>(section, "[name=stop]");
  const bars = part(section, "[data-bars]");
  let stopped = false;
  const connection = await openPanel(section, {
    onFrame: ({ direction, type }) => {
      if (!stopped || direction !== "received" || type !== "ERROR") return;
      showResult(section, "Stopped: the server confirmed the cancel");
      start.disabled = false;
    },
  });
  if (connection === undefined) return;
  const dashboard = new DashboardClient(connection);
  stop.disabled = true;
  start.addEventListener("click", async () => {
    stopped = false;
    start.disabled = true;
    stop.disabled = false;
    bars.replaceChildren();
    showResult(section, "Receiving readings.");
    try {
      for await (const { value } of dashboard.readings()) {
        if (stopped) break;
        drawBar(bars, value);
      }
    } catch (error) {
      if (!(error instanceof StatusError)) throw error;
      showResult(section, error.message);
    }
    if (!stopped) {
      showResult(section, "The server ended the stream.");
      start.disabled = false;
      stop.disabled = true;
    }
  });
  stop.addEventListener("click", () => {
    stopped = true;
    stop.disabled = true;
    showResult(section, "Stopping: the loop ends at the next reading and cancels the call.");
  });
}
