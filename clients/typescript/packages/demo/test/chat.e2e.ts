import { expect, frames, openDemo, panel, test } from "./demo-page.js";

test("echoes each line on one call: ITEMs go out and come back, with the round trip of each", async ({ page }) => {
  await openDemo(page);
  const chat = panel(page, "Bidirectional stream");
  const conversation = chat.getByRole("list", { name: "Conversation" }).getByRole("listitem");
  for (const line of ["first", "second"]) {
    await chat.getByLabel("Message").fill(line);
    await chat.getByRole("button", { name: "Send" }).click();
    await expect(conversation.filter({ hasText: new RegExp(`^Server: ${line} \\(\\d+ ms\\)$`) })).toHaveCount(1);
  }
  await expect(conversation.filter({ hasText: /^You: / })).toHaveCount(2);
  await expect(frames(chat).filter({ hasText: /^sent CALL #\d+ chat\/echo/ })).toHaveCount(1);
  await expect(frames(chat).filter({ hasText: /^sent ITEM #\d+/ })).toHaveCount(2);
  await expect(frames(chat).filter({ hasText: /^received ITEM #\d+/ })).toHaveCount(2);
});
