import { expect, openDemo, panel, test } from "./demo-page.js";

const ENDED = "Session ended, reload the page";
const QUIET_MS = 1_000;
const GREETING = "Unary call";
const DASHBOARD = "Server stream";
const CHAT = "Bidirectional stream";
const CALLBACK = "Server calls and notifications";
const TITLES = [GREETING, DASHBOARD, CHAT, CALLBACK];

test("keeps the session-ended line on every panel when the server closes the sockets with calls pending", async ({
  page,
}) => {
  const sockets: { close(): Promise<void> }[] = [];
  await page.routeWebSocket(/\/rt$/, (socket) => {
    socket.connectToServer();
    sockets.push(socket);
  });
  await openDemo(page);

  const dashboard = panel(page, DASHBOARD);
  await dashboard.getByRole("button", { name: "Start" }).click();
  await expect(dashboard.getByRole("img", { name: /^Latest reading/ }).locator(":scope > *").nth(1)).toBeVisible();

  const chat = panel(page, CHAT);
  await chat.getByLabel("Message").fill("hello");
  await chat.getByRole("button", { name: "Send" }).click();
  await expect(chat.getByRole("list", { name: "Conversation" }).getByText(/^Server: hello/)).toBeVisible();

  const callback = panel(page, CALLBACK);
  await callback.getByRole("button", { name: "Call me" }).click();
  await expect(callback.getByText("May I send you a notification?")).toBeVisible();

  expect(sockets).toHaveLength(4);
  await Promise.all(sockets.map((socket) => socket.close()));

  for (const title of TITLES) await expect(panel(page, title).getByRole("status")).toHaveText(ENDED);
  await expect(callback.getByText("May I send you a notification?")).toBeHidden();
  await expect(callback.getByRole("button", { name: "Yes" })).toBeHidden();
  await page.waitForTimeout(QUIET_MS);
  for (const title of TITLES) await expect(panel(page, title).getByRole("status")).toHaveText(ENDED);
  for (const title of TITLES) await expect(panel(page, title).getByRole("button").first()).toBeDisabled();
});
