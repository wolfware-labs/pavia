import { expect, frames, openDemo, panel, test } from "./demo-page.js";

const TITLE = "Server calls and notifications";
const QUIET_MS = 1_000;
const TIMEOUT_MS = 10_000;

test("asks the newcomer with a server call, then notifies the visitor who was there first", async ({ page }) => {
  await openDemo(page);
  const first = panel(page, TITLE);
  await first.getByLabel("Name").fill("Ana");
  await first.getByRole("button", { name: "Join" }).click();
  await expect(first.getByRole("status")).toHaveText("Joined. Nobody was told.");

  const otherPage = await page.context().newPage();
  await openDemo(otherPage);
  const second = panel(otherPage, TITLE);
  await second.getByLabel("Name").fill("Ben");
  await second.getByRole("button", { name: "Join" }).click();
  await expect(second.getByText("Tell the 1 other visitor that Ben joined?")).toBeVisible();
  await expect(frames(second).filter({ hasText: /^received CALL #\d+ visitors\/confirm/ })).toHaveCount(1);
  await second.getByRole("button", { name: "Yes" }).click();
  await expect(second.getByRole("status")).toHaveText("Joined. Told 1 other visitor.");
  await expect(frames(second).filter({ hasText: /^sent RESULT #\d+/ })).toHaveCount(1);

  await expect(first.getByRole("list", { name: "Notifications" }).getByRole("listitem")).toHaveText("Ben joined");
  await expect(frames(first).filter({ hasText: /^received NOTIFY #\d+ visitors\/joined/ })).toHaveCount(1);
});

test("counts only the tabs that are still open when a tab reloads and joins again", async ({ page }) => {
  await openDemo(page);
  const first = panel(page, TITLE);
  await first.getByLabel("Name").fill("Ana");
  await first.getByRole("button", { name: "Join" }).click();
  await expect(first.getByRole("status")).toHaveText("Joined. Nobody was told.");

  const otherPage = await page.context().newPage();
  await openDemo(otherPage);
  const second = panel(otherPage, TITLE);
  await second.getByLabel("Name").fill("Ben");
  await second.getByRole("button", { name: "Join" }).click();
  await second.getByRole("button", { name: "Yes" }).click();
  await expect(second.getByRole("status")).toHaveText("Joined. Told 1 other visitor.");

  await otherPage.reload();
  const reloaded = panel(otherPage, TITLE);
  await reloaded.getByLabel("Name").fill("Ben");
  await reloaded.getByRole("button", { name: "Join" }).click();
  await expect(reloaded.getByText("Tell the 1 other visitor that Ben joined?")).toBeVisible();
  await reloaded.getByRole("button", { name: "Yes" }).click();
  await expect(reloaded.getByRole("status")).toHaveText("Joined. Told 1 other visitor.");
});

test("lets a tab join once, and offers Join again after a refused name", async ({ page }) => {
  await openDemo(page);
  const visitors = panel(page, TITLE);
  const join = visitors.getByRole("button", { name: "Join" });
  await join.click();
  await expect(visitors.getByRole("status")).toHaveText("Type a name first: the name is empty.");
  await expect(join).toBeEnabled();
  await visitors.getByLabel("Name").fill("Ana");
  await join.click();
  await expect(visitors.getByRole("status")).toHaveText("Joined. Nobody was told.");
  await expect(join).toBeDisabled();
});

test("tells nobody when the newcomer answers No, and counts the answer as 0", async ({ page }) => {
  await openDemo(page);
  const first = panel(page, TITLE);
  await first.getByLabel("Name").fill("Ana");
  await first.getByRole("button", { name: "Join" }).click();
  await expect(first.getByRole("status")).toHaveText("Joined. Nobody was told.");

  const otherPage = await page.context().newPage();
  await openDemo(otherPage);
  const second = panel(otherPage, TITLE);
  await second.getByLabel("Name").fill("Ben");
  await second.getByRole("button", { name: "Join" }).click();
  await second.getByRole("button", { name: "No" }).click();
  await expect(second.getByRole("status")).toHaveText("Joined. Nobody was told.");
  await expect(second.getByText("Tell the 1 other visitor that Ben joined?")).toBeHidden();
  await page.waitForTimeout(QUIET_MS);
  await expect(frames(first).filter({ hasText: /^received NOTIFY #\d+ visitors\/joined/ })).toHaveCount(0);
  await expect(first.getByRole("list", { name: "Notifications" }).getByRole("listitem")).toHaveCount(0);
});

test("tells nobody when the newcomer does not answer before the confirm deadline", async ({ page }) => {
  await openDemo(page);
  const first = panel(page, TITLE);
  await first.getByLabel("Name").fill("Ana");
  await first.getByRole("button", { name: "Join" }).click();
  await expect(first.getByRole("status")).toHaveText("Joined. Nobody was told.");

  const otherPage = await page.context().newPage();
  await openDemo(otherPage);
  const second = panel(otherPage, TITLE);
  await second.getByLabel("Name").fill("Ben");
  await second.getByRole("button", { name: "Join" }).click();
  await expect(second.getByText("Tell the 1 other visitor that Ben joined?")).toBeVisible();
  await expect(second.getByText("Tell the 1 other visitor that Ben joined?")).toBeHidden({ timeout: TIMEOUT_MS });
  await expect(second.getByRole("status")).toHaveText("Joined. Nobody was told.");
  await expect(frames(first).filter({ hasText: /^received NOTIFY #\d+ visitors\/joined/ })).toHaveCount(0);
});
