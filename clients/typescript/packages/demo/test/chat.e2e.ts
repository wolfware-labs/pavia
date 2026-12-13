import { expect, frames, openDemo, panel, test } from "./demo-page.js";

test("echoes each line on one call: ITEMs go out and come back, with the wire time of each", async ({ page }) => {
  await openDemo(page);
  const chat = panel(page, "Bidirectional stream");
  const conversation = chat.getByRole("list", { name: "Conversation" }).getByRole("listitem");
  for (const line of ["first", "second"]) {
    await chat.getByLabel("Message").fill(line);
    await chat.getByRole("button", { name: "Send" }).click();
    await expect(conversation.filter({ hasText: new RegExp(`^Server: ${line} \\(\\d+\\.\\d ms\\)$`) })).toHaveCount(1);
  }
  await expect(conversation.filter({ hasText: /^You: / })).toHaveCount(2);
  await expect(frames(chat).filter({ hasText: /^sent CALL #\d+ chat\/echo/ })).toHaveCount(1);
  await expect(frames(chat).filter({ hasText: /^sent ITEM #\d+/ })).toHaveCount(2);
  await expect(frames(chat).filter({ hasText: /^received ITEM #\d+/ })).toHaveCount(2);
});

test("ends the call on a line of 501 characters, then opens a new call for the next line", async ({ page }) => {
  await openDemo(page);
  const chat = panel(page, "Bidirectional stream");
  const conversation = chat.getByRole("list", { name: "Conversation" }).getByRole("listitem");
  await chat.getByLabel("Message").fill("a".repeat(501));
  await chat.getByRole("button", { name: "Send" }).click();
  await expect(chat.getByRole("status")).toHaveText(
    "The server ended the call: the line is longer than 500 characters. Send another line to start a new one.",
  );
  await expect(frames(chat).filter({ hasText: /^received ERROR #\d+/ })).toHaveCount(1);

  await chat.getByLabel("Message").fill("next");
  await chat.getByRole("button", { name: "Send" }).click();
  await expect(conversation.filter({ hasText: /^Server: next \(\d+\.\d ms\)$/ })).toHaveCount(1);
  await expect(frames(chat).filter({ hasText: /^sent CALL #\d+ chat\/echo/ })).toHaveCount(2);
});

test("sends nothing for an empty line", async ({ page }) => {
  await openDemo(page);
  const chat = panel(page, "Bidirectional stream");
  await chat.getByRole("button", { name: "Send" }).click();
  await expect(chat.getByRole("list", { name: "Conversation" }).getByRole("listitem")).toHaveCount(0);
  await expect(frames(chat).filter({ hasText: /^sent CALL #\d+ chat\/echo/ })).toHaveCount(0);
  await expect(chat.getByRole("status")).toHaveText("Connected.");
});

test("keeps the newest 200 lines of a long conversation", async ({ page }) => {
  await openDemo(page);
  const chat = panel(page, "Bidirectional stream");
  const conversation = chat.getByRole("list", { name: "Conversation" }).getByRole("listitem");
  for (let line = 0; line < 101; line++) {
    await chat.getByLabel("Message").fill(`line ${line}`);
    await chat.getByRole("button", { name: "Send" }).click();
  }
  await expect(conversation.filter({ hasText: /^Server: line 100 / })).toHaveCount(1);
  await expect(conversation).toHaveCount(200);
  await expect(frames(chat)).toHaveCount(200);
  await expect(conversation.filter({ hasText: /^You: line 0$/ })).toHaveCount(0);
});
