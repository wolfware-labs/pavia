import { expect, frames, openDemo, panel, test } from "./demo-page.js";

const QUIET_MS = 1_000;
const STOPPED = "Stopped: the page sent CANCEL, which the server answers with ERROR CANCELLED (see the frames)";

test("draws the readings, and Stop sends a CANCEL that the server answers with ERROR and no ITEM after it", async ({
  page,
}) => {
  await openDemo(page);
  const dashboard = panel(page, "Server stream");
  await dashboard.getByRole("button", { name: "Start" }).click();
  const chart = dashboard.getByRole("img", { name: /^Latest reading/ });
  await expect(chart.locator(":scope > *").nth(2)).toBeVisible();
  await expect(chart).toHaveAccessibleName(/^Latest reading: \d+$/);
  await expect(frames(dashboard).filter({ hasText: /^sent CALL #\d+ dashboard\/readings/ })).toHaveCount(1);
  await expect(frames(dashboard).filter({ hasText: /^received ITEM #\d+/ }).nth(2)).toBeVisible();
  await dashboard.getByRole("button", { name: "Stop" }).click();
  await expect(frames(dashboard).filter({ hasText: /^sent CANCEL #\d+/ })).toHaveCount(1);
  await expect(frames(dashboard).filter({ hasText: /^received ERROR #\d+/ })).toHaveCount(1);
  await expect(dashboard.getByRole("status")).toHaveText(STOPPED);
  await page.waitForTimeout(QUIET_MS);
  const lines = await frames(dashboard).allInnerTexts();
  const afterError = lines.slice(lines.findIndex((line) => line.startsWith("received ERROR")) + 1);
  expect(afterError.filter((line) => line.startsWith("received ITEM"))).toEqual([]);
});
