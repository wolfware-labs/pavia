import process from "node:process";
import { expect, test, type Page } from "@playwright/test";

async function open(page: Page): Promise<void> {
  const url = process.env["PAVIA_DASHBOARD_URL"];
  if (!url) throw new Error("The dashboard server did not print its URL");
  await page.goto(url);
}

async function chart(page: Page, minimum: number) {
  await page.getByRole("listitem").nth(minimum - 1).waitFor({ state: "attached", timeout: 15_000 });
  return page.evaluate(() => {
    const list = document.querySelector("ol")!;
    const height = list.getBoundingClientRect().height;
    const bars = Array.from(list.children, (bar) => {
      const label = bar.getAttribute("aria-label");
      const match = label?.match(/^Tick (\d+), value (\d+)$/);
      if (!match) throw new Error(`Invalid reading label: ${label}`);
      return {
        tick: Number(match[1]),
        value: Number(match[2]),
        caption: bar.querySelector(".tick")?.textContent,
        ratio: bar.getBoundingClientRect().height / height,
      };
    });
    return {
      bars,
      tick: document.querySelector("#tick")!.textContent,
      value: document.querySelector("#value")!.textContent,
    };
  });
}

test("bars and the latest reading follow the wave on every tick", async ({ page }) => {
  await open(page);
  const { bars, tick, value } = await chart(page, 6);
  expect(bars.length).toBeGreaterThanOrEqual(6);
  for (const [index, bar] of bars.entries()) {
    const p = bar.tick % 40;
    expect(bar.value).toBe(10 + Math.min(p, 40 - p) * 4);
    expect(bar.caption).toBe(String(bar.tick));
    expect(Math.abs(bar.ratio - bar.value / 100)).toBeLessThanOrEqual(0.02);
    if (index > 0) expect(bar.tick).toBe(bars[index - 1]!.tick + 1);
  }
  const latest = bars.at(-1)!;
  expect(tick).toBe(String(latest.tick));
  expect(value).toBe(String(latest.value));
});

test("tabs share live readings without replay on open or reload", async ({ page, context }) => {
  await open(page);
  const first = (await chart(page, 4)).bars[0]!.tick;
  const second = await context.newPage();
  await open(second);
  const { bars } = await chart(second, 3);
  expect(bars[0]!.tick).toBeGreaterThan(first + 3);
  const last = bars.at(-1)!;
  const name = `Tick ${last.tick}, value ${last.value}`;
  await expect(page.getByRole("listitem", { name, exact: true })).toBeAttached();
  const original = await chart(page, 4);
  for (const { tick, value } of bars) {
    expect(original.bars).toContainEqual(expect.objectContaining({ tick, value }));
  }
  const beforeReload = (await chart(second, 3)).bars.at(-1)!.tick;
  await page.reload();
  expect((await chart(page, 1)).bars[0]!.tick).toBeGreaterThanOrEqual(beforeReload);
});

test("the chart keeps the latest 40 readings", async ({ page }) => {
  await open(page);
  const start = (await chart(page, 1)).bars[0]!.tick;
  await page.waitForFunction(
    (tick) => Number(document.querySelector("#tick")!.textContent) >= tick + 41,
    start,
    { timeout: 45_000 },
  );
  const { bars, tick } = await chart(page, 1);
  expect(bars).toHaveLength(40);
  expect(bars.at(-1)!.tick).toBe(Number(tick));
  expect(bars.at(-1)!.tick - bars[0]!.tick).toBe(39);
});
