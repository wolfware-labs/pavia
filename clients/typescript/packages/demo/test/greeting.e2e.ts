import { expect, frames, openDemo, panel, test } from "./demo-page.js";

test("greets a name: a CALL goes out and a RESULT comes back", async ({ page }) => {
  await openDemo(page);
  const greeting = panel(page, "Unary call");
  await greeting.getByLabel("Name").fill("Ana");
  await greeting.getByRole("button", { name: "Greet" }).click();
  await expect(greeting.getByRole("status")).toHaveText("Hello, Ana!");
  await expect(frames(greeting).filter({ hasText: /^sent CALL #\d+ greeting\/hello/ })).toHaveCount(1);
  await expect(frames(greeting).filter({ hasText: /^received RESULT #\d+/ })).toHaveCount(1);
});

test("explains an empty name from the typed error: a CALL goes out and an ERROR comes back", async ({ page }) => {
  await openDemo(page);
  const greeting = panel(page, "Unary call");
  await greeting.getByRole("button", { name: "Greet" }).click();
  await expect(greeting.getByRole("status")).toHaveText("Type a name first: the name is empty.");
  await expect(frames(greeting).filter({ hasText: /^sent CALL #\d+ greeting\/hello/ })).toHaveCount(1);
  await expect(frames(greeting).filter({ hasText: /^received ERROR #\d+/ })).toHaveCount(1);
});
