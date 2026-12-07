import { countAndBreak, pastCredit } from "./streams.js";

const SCENARIOS = { countAndBreak, pastCredit };

declare global {
  interface Window {
    e2e: typeof SCENARIOS;
  }
}

window.e2e = SCENARIOS;
