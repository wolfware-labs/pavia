import type { BenchRunOptions } from "vitest";

export const RUN: BenchRunOptions =
  process.env["PAVIA_BENCH_CHECK"] === "1" ? { time: 0, iterations: 3, warmup: false } : {};
