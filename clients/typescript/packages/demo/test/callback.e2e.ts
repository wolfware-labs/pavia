import { performance } from "node:perf_hooks";
import { expect, frames, openDemo, panel, test } from "./demo-page.js";

const TITLE = "Server calls and notifications";
const CHAT = "Bidirectional stream";
const QUESTION = "May I send you a notification?";
const SENT = "The server called you, then sent you a notification.";
const NOTHING_SENT = "The server called you. You did not say yes, so it sent nothing.";
const NOTICE = /^Notification from the server: You answered yes after \d+ ms\.$/;
const QUIET_MS = 1_000;
const THINK_MS = 300;
const TIMEOUT_MS = 10_000;

test("calls the tab back with a question, and on Yes sends it a notification", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  await callback.getByRole("button", { name: "Call me" }).click();
  await expect(callback.getByText(QUESTION)).toBeVisible();
  const shown = performance.now();
  await expect(frames(callback).filter({ hasText: /^sent CALL #\d+ callback\/request/ })).toHaveCount(1);
  await expect(frames(callback).filter({ hasText: /^received CALL #\d+ callback\/confirm/ })).toHaveCount(1);
  await page.waitForTimeout(THINK_MS);
  const waited = Math.floor(performance.now() - shown);
  await callback.getByRole("button", { name: "Yes" }).click();
  await expect(callback.getByText(NOTICE)).toBeVisible();
  const told = await callback.getByText(NOTICE).textContent();
  expect(Number(/(\d+) ms/.exec(told ?? "")?.[1])).toBeGreaterThanOrEqual(waited);
  await expect(callback.getByRole("status")).toHaveText(SENT);
  await expect(frames(callback).filter({ hasText: /^sent RESULT #\d+/ })).toHaveCount(1);
  await expect(frames(callback).filter({ hasText: /^received NOTIFY #\d+ callback\/notice/ })).toHaveCount(1);
  await expect(frames(callback).filter({ hasText: /^received RESULT #\d+/ })).toHaveCount(1);
});

test("a keyboard user answers: focus moves to Yes, the question is announced, focus returns", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  const live = callback.locator('[aria-live="polite"]');
  await expect(live).toBeAttached();
  await expect(live).toBeEmpty();
  const callMe = callback.getByRole("button", { name: "Call me" });
  await expect(callMe).toBeEnabled();
  await callMe.focus();
  await page.keyboard.press("Enter");
  await expect(live).toHaveText(QUESTION);
  await expect(callback.getByRole("button", { name: "Yes" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(callback.getByRole("status")).toHaveText(SENT);
  await expect(callMe).toBeFocused();
});

test("a question that arrives while you type elsewhere leaves your focus alone", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  const callMe = callback.getByRole("button", { name: "Call me" });
  const message = panel(page, CHAT).getByLabel("Message");
  await expect(callMe).toBeEnabled();
  await expect(message).toBeEnabled();
  const handles = [await callMe.elementHandle(), await message.elementHandle()];
  await page.evaluate(([call, field]) => {
    (call as HTMLElement).click();
    (field as HTMLElement).focus();
  }, handles);
  await expect(callback.getByText(QUESTION)).toBeVisible();
  await page.keyboard.type("hello");
  await expect(message).toBeFocused();
  await expect(message).toHaveValue("hello");
  await expect(callback.getByRole("button", { name: "Yes" })).not.toBeFocused();
  await callback.getByRole("button", { name: "No" }).click();
  await expect(callback.getByRole("status")).toHaveText(NOTHING_SENT);
});

test("sends nothing when the answer is No", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  const callMe = callback.getByRole("button", { name: "Call me" });
  await callMe.click();
  await callback.getByRole("button", { name: "No" }).click();
  await expect(callback.getByRole("status")).toHaveText(NOTHING_SENT);
  await expect(callback.getByText(QUESTION)).toBeHidden();
  await expect(callMe).toBeEnabled();
  await page.waitForTimeout(QUIET_MS);
  await expect(frames(callback).filter({ hasText: /^received NOTIFY #\d+ callback\/notice/ })).toHaveCount(0);
  await expect(callback.getByText(/^Notification from the server:/)).toHaveCount(0);
});

test("a No after a Yes clears the notice", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  const callMe = callback.getByRole("button", { name: "Call me" });
  await callMe.click();
  await callback.getByRole("button", { name: "Yes" }).click();
  await expect(callback.getByText(NOTICE)).toBeVisible();
  await expect(callMe).toBeEnabled();
  await callMe.click();
  await callback.getByRole("button", { name: "No" }).click();
  await expect(callback.getByRole("status")).toHaveText(NOTHING_SENT);
  await expect(callback.getByText(/^Notification from the server:/)).toHaveCount(0);
});

test("a double click sends one request", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  await callback.getByRole("button", { name: "Call me" }).dblclick();
  await callback.getByRole("button", { name: "No" }).click();
  await expect(callback.getByRole("status")).toHaveText(NOTHING_SENT);
  await expect(frames(callback).filter({ hasText: /^sent CALL #\d+ callback\/request/ })).toHaveCount(1);
  await expect(frames(callback).filter({ hasText: /^received CALL #\d+ callback\/confirm/ })).toHaveCount(1);
});

test("closes the question and sends nothing when the answer does not come before the deadline", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  await callback.getByRole("button", { name: "Call me" }).click();
  await expect(callback.getByText(QUESTION)).toBeVisible();
  const message = panel(page, CHAT).getByLabel("Message");
  await expect(message).toBeEnabled();
  await message.focus();
  await expect(callback.getByText(QUESTION)).toBeHidden({ timeout: TIMEOUT_MS });
  await expect(message).toBeFocused();
  await expect(callback.getByRole("status")).toHaveText(NOTHING_SENT);
  await expect(frames(callback).filter({ hasText: /^received CANCEL #\d+/ })).toHaveCount(1);
  await expect(frames(callback).filter({ hasText: /^received NOTIFY #\d+ callback\/notice/ })).toHaveCount(0);
});

test("answers a second request after the first", async ({ page }) => {
  await openDemo(page);
  const callback = panel(page, TITLE);
  const callMe = callback.getByRole("button", { name: "Call me" });
  for (const count of [1, 2]) {
    await callMe.click();
    await callback.getByRole("button", { name: "Yes" }).click();
    await expect(frames(callback).filter({ hasText: /^received NOTIFY #\d+ callback\/notice/ })).toHaveCount(count);
    await expect(callback.getByRole("status")).toHaveText(SENT);
    await expect(callMe).toBeEnabled();
  }
  await expect(callback.getByText(NOTICE)).toBeVisible();
});
