import type { Ending } from "@pavia/client";

/** How a session ended, with the fields JSON can carry. */
export interface EndingSummary {
  kind: string;
  by?: string | undefined;
  code?: number | undefined;
}

/** Keep only the fields shared by browser scenario results. */
export function summarize(ending: Ending): EndingSummary {
  return ending.kind === "closed" ? { kind: ending.kind, by: ending.by, code: ending.code } : { kind: ending.kind };
}
