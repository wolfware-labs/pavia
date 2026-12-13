import { expect, frames, openDemo, panel, test } from "./demo-page.js";

const PANELS = ["Unary call", "Server stream", "Bidirectional stream", "Server calls and notifications"];

test("every panel connects and logs the handshake", async ({ page }) => {
  await openDemo(page);
  for (const title of PANELS) {
    const log = frames(panel(page, title));
    await expect(log.filter({ hasText: /^sent HELLO #0/ })).toHaveCount(1);
    await expect(log.filter({ hasText: /^received WELCOME #0/ })).toHaveCount(1);
  }
});
