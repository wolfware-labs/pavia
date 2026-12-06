import { countAndBreak, pastCredit } from "./streams.js";

declare global {
  interface Window {
    e2e: { countAndBreak: typeof countAndBreak; pastCredit: typeof pastCredit };
  }
}

window.e2e = { countAndBreak, pastCredit };
