import { expect, openDemo, panel, test } from "./demo-page.js";

const ENDED = "Session ended, reload the page";
const QUIET_MS = 1_000;
const GREETING = "Unary call";
const DASHBOARD = "Server stream";
const CHAT = "Bidirectional stream";
const VISITORS = "Server calls and notifications";
const TITLES = [GREETING, DASHBOARD, CHAT, VISITORS];

test("keeps the session-ended line on every panel when the server closes the sockets with calls pending", async ({
  page,
}) => {
  const first = await page.context().newPage();
  await openDemo(first);
  const earlier = panel(first, VISITORS);
  await earlier.getByLabel("Name").fill("Ana");
  await earlier.getByRole("button", { name: "Join" }).click();
  await expect(earlier.getByRole("status")).toHaveText("Joined. Nobody was told.");

  const sockets: { close(): Promise<void> }[] = [];
  await page.routeWebSocket(/\/rt$/, (socket) => {
    socket.connectToServer();
    sockets.push(socket);
  });
  await openDemo(page);

  const dashboard = panel(page, DASHBOARD);
  await dashboard.getByRole("button", { name: "Start" }).click();
  await expect(dashboard.getByRole("img", { name: "Latest readings" }).locator(":scope > *").nth(1)).toBeVisible();

  const chat = panel(page, CHAT);
  await chat.getByLabel("Message").fill("hello");
  await chat.getByRole("button", { name: "Send" }).click();
  await expect(chat.getByRole("list", { name: "Conversation" }).getByText(/^Server: hello/)).toBeVisible();

  const visitors = panel(page, VISITORS);
  await visitors.getByLabel("Name").fill("Ben");
  await visitors.getByRole("button", { name: "Join" }).click();
  await expect(visitors.getByText("Tell the 1 other visitor that Ben joined?")).toBeVisible();

  expect(sockets).toHaveLength(4);
  await Promise.all(sockets.map((socket) => socket.close()));

  for (const title of TITLES) await expect(panel(page, title).getByRole("status")).toHaveText(ENDED);
  await page.waitForTimeout(QUIET_MS);
  for (const title of TITLES) await expect(panel(page, title).getByRole("status")).toHaveText(ENDED);
  for (const title of TITLES) await expect(panel(page, title).getByRole("button").first()).toBeDisabled();
});
