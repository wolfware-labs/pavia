import type { Ending } from "@pavia/client";

export interface EndingSummary {
  kind: string;
  by?: string | undefined;
  code?: number | undefined;
}

export function summarize(ending: Ending): EndingSummary {
  return ending.kind === "closed" ? { kind: ending.kind, by: ending.by, code: ending.code } : { kind: ending.kind };
}
