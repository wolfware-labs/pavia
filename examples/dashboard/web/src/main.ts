import { connect } from "@pavia/client";
import { CONTRACT, registerDashboardHandlers } from "./contract.js";

const MAX_READINGS = 40;
const bars = document.querySelector("ol")!;
const latest = document.querySelector("#value")!;
const counter = document.querySelector("#tick")!;
const status = document.querySelector<HTMLElement>("[role=status]")!;

const handlers = registerDashboardHandlers({
  reading({ tick, value }) {
    latest.textContent = String(value);
    counter.textContent = String(tick);

    const bar = document.createElement("li");
    bar.style.height = `${value}%`;
    bar.title = `Tick ${tick}, value ${value}`;
    bar.setAttribute("aria-label", bar.title);
    const label = document.createElement("span");
    label.className = "tick";
    label.textContent = String(tick);
    bar.append(label);
    bars.append(bar);
    while (bars.childElementCount > MAX_READINGS) bars.firstElementChild!.remove();
  },
});

const url = new URL("/rt", location.href);
url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
try {
  const connection = await connect(url, { codecs: ["cbor"], contract: CONTRACT, handlers });
  status.textContent = "Live";
  status.className = "live";
  connection.addEventListener("close", () => {
    status.textContent = "Disconnected";
    status.className = "";
  }, { once: true });
} catch {
  status.textContent = "Connection failed";
}
