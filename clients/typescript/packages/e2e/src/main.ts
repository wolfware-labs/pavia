import { ask, session } from "./calls.js";
import { countAndBreak, echo, pastCredit, slowConsumer, upload } from "./streams.js";

const SCENARIOS = { session, ask, countAndBreak, pastCredit, upload, echo, slowConsumer };

declare global {
  interface Window {
    e2e: typeof SCENARIOS;
  }
}

window.e2e = SCENARIOS;
