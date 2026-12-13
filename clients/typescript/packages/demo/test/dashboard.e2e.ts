import { expect, frames, openDemo, panel, test } from "./demo-page.js";

const QUIET_MS = 1_000;

test("draws a bar for each reading the server streams", async ({ page }) => {
  await openDemo(page);
  const dashboard = panel(page, "Server stream");
  await dashboard.getByRole("button", { name: "Start" }).click();
  await expect(dashboard.getByRole("img", { name: "Latest readings" }).locator(":scope > *").nth(2)).toBeVisible();
  await expect(frames(dashboard).filter({ hasText: /^sent CALL #\d+ dashboard\/readings/ })).toHaveCount(1);
  await expect(frames(dashboard).filter({ hasText: /^received ITEM #\d+/ }).nth(2)).toBeVisible();
});

test("stops the stream with a CANCEL, and the server answers ERROR with no ITEM after it", async ({ page }) => {
  await openDemo(page);
  const dashboard = panel(page, "Server stream");
  await dashboard.getByRole("button", { name: "Start" }).click();
  await expect(frames(dashboard).filter({ hasText: /^received ITEM #\d+/ }).nth(1)).toBeVisible();
  await dashboard.getByRole("button", { name: "Stop" }).click();
  await expect(frames(dashboard).filter({ hasText: /^sent CANCEL #\d+/ })).toHaveCount(1);
  await expect(frames(dashboard).filter({ hasText: /^received ERROR #\d+/ })).toHaveCount(1);
  await expect(dashboard.getByRole("status")).toHaveText("Stopped: the server confirmed the cancel");
  const afterError = async () => {
    const lines = await frames(dashboard).allInnerTexts();
    return lines.slice(lines.findIndex((line) => line.startsWith("received ERROR")) + 1);
  };
  await page.waitForTimeout(QUIET_MS);
  const later = await afterError();
  expect(later.filter((line) => line.startsWith("received ITEM"))).toEqual([]);
});
