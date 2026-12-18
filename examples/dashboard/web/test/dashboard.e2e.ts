import process from "node:process";
import { expect, test } from "@playwright/test";

test("the dashboard shows three readings with increasing ticks", async ({ page }) => {
  const url = process.env["PAVIA_DASHBOARD_URL"];
  if (!url) throw new Error("The dashboard server did not print its URL");
  await page.goto(url);
  const bars = page.getByRole("listitem");
  await expect.poll(async () => {
    const ticks = (await bars.locator(".tick").allTextContents()).map(Number);
    return ticks.length >= 3 && ticks.every((tick, i) => Number.isInteger(tick) && (i === 0 || tick > ticks[i - 1]!));
  }, { timeout: 5000 }).toBe(true);
});
