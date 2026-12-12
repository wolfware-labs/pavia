import { countAndBreak, echo, pastCredit, upload } from "./streams.js";

const SCENARIOS = { countAndBreak, pastCredit, upload, echo };

declare global {
  interface Window {
    e2e: typeof SCENARIOS;
  }
}

window.e2e = SCENARIOS;
