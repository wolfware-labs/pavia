import process from "node:process";
import { expect, test as base, type BrowserContext, type Page } from "@playwright/test";

const credentials = { ana: "demo-amber", ben: "demo-blue", cy: "demo-coral" };
type User = keyof typeof credentials;

const test = base.extend<{ visitor: () => Promise<Page> }>({
  visitor: async ({ browser }, use) => {
    const contexts = new Set<BrowserContext>();
    try {
      await use(async () => {
        const context = await browser.newContext();
        contexts.add(context);
        return context.newPage();
      });
    } finally {
      await Promise.all([...contexts].map((context) => context.close()));
    }
  },
});

async function open(page: Page): Promise<void> {
  const url = process.env["PAVIA_CHAT_URL"];
  if (!url) throw new Error("The chat server did not print its URL");
  await page.goto(url);
}

async function signIn(page: Page, user: User): Promise<void> {
  await open(page);
  await page.getByLabel("Example credential").fill(credentials[user]);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("status")).toHaveText(`Signed in as ${user}`);
}

async function join(page: Page, room = "general"): Promise<void> {
  await page.getByRole("combobox").selectOption(room);
  await page.getByRole("button", { name: "Join" }).click();
  await expect(page.getByRole("status")).toHaveText(`Joined ${room}`);
}

async function say(page: Page, text: string): Promise<void> {
  await page.getByLabel("Room message").fill(text);
  await page.getByRole("button", { name: "Send" }).click();
}

async function sendWhisper(page: Page, to: string, text: string): Promise<void> {
  await page.getByLabel("Recipient").fill(to);
  await page.getByLabel("Private message").fill(text);
  await page.getByRole("button", { name: "Whisper" }).click();
}

async function whisper(page: Page, to: string, text: string): Promise<void> {
  await sendWhisper(page, to, text);
  await expect(page.getByLabel("Private message")).toHaveValue("");
  await expect(page.getByRole("status")).toHaveText("Whisper accepted");
}

test("only members can speak and a room message reaches another member", async ({ page: ana, visitor }) => {
  const ben = await visitor();
  const second = await ben.context().newPage();
  const cy = await visitor();
  await signIn(ana, "ana");
  await signIn(ben, "ben");
  await signIn(second, "ben");
  await signIn(cy, "cy");
  await join(ben);
  await say(ana, "Too early");
  await expect(ana.getByRole("status")).toHaveText("PERMISSION_DENIED: join the room before sending");
  await join(ana);
  await say(ana, "Welcome to the room");
  for (const member of [ana, ben]) {
    await expect(member.getByRole("log")).toContainText("#general · ana");
    await expect(member.getByRole("log")).toContainText("Welcome to the room");
  }
  await whisper(ana, "ben", "After general");
  await whisper(ana, "cy", "After general");
  for (const outsider of [second, cy]) {
    await expect(outsider.getByRole("log")).toContainText("After general");
    await expect(outsider.getByRole("log")).not.toContainText("Welcome to the room");
  }
  await expect(ben.getByRole("log")).not.toContainText("Too early");
  await ana.getByRole("button", { name: "Leave" }).click();
  await expect(ana.getByRole("status")).toHaveText("Left general");
  await say(ana, "Too late");
  await expect(ana.getByRole("status")).toHaveText("PERMISSION_DENIED: join the room before sending");
});

test("random reaches its members and skips general", async ({ page: ana, visitor }) => {
  const ben = await visitor();
  const cy = await visitor();
  await signIn(ana, "ana");
  await signIn(ben, "ben");
  await signIn(cy, "cy");
  await join(ana, "random");
  await join(ben, "random");
  await join(cy);
  await say(ana, "Only random");
  await expect(ben.getByRole("log")).toContainText("#random · ana");
  await expect(ben.getByRole("log")).toContainText("Only random");
  await whisper(ana, "cy", "After random");
  await expect(cy.getByRole("log")).toContainText("After random");
  await expect(cy.getByRole("log")).not.toContainText("Only random");
});

test("a whisper reaches both of ben's tabs and skips cy", async ({ page: ana, visitor }) => {
  const ben = await visitor();
  const second = await ben.context().newPage();
  const cy = await visitor();
  await signIn(ana, "ana");
  await signIn(ben, "ben");
  await signIn(second, "ben");
  await signIn(cy, "cy");
  await whisper(ana, "ben", "Both tabs");
  for (const tab of [ben, second]) {
    await expect(tab.getByRole("log")).toContainText("Whisper · ana");
    await expect(tab.getByRole("log")).toContainText("Both tabs");
  }
  await whisper(ana, "cy", "For cy");
  await expect(cy.getByRole("log")).toContainText("For cy");
  await expect(cy.getByRole("log")).not.toContainText("Both tabs");
});

test("a name cannot sign in and whispers give the same response online and offline", async ({ page: ana, visitor }) => {
  const cy = await visitor();
  await signIn(ana, "ana");
  await open(cy);
  await cy.getByLabel("Example credential").fill("ben");
  await cy.getByRole("button", { name: "Sign in" }).click();
  await expect(cy.getByRole("status")).toHaveText("UNAUTHENTICATED");
  await cy.getByLabel("Example credential").fill(credentials.cy);
  await cy.getByRole("button", { name: "Sign in" }).click();
  await expect(cy.getByRole("status")).toHaveText("Signed in as cy");
  await whisper(ana, "ben", "Offline");
  const ben = await visitor();
  await signIn(ben, "ben");
  await whisper(ana, "ben", "Online");
  await expect(ben.getByRole("log")).toContainText("Online");
  await expect(ben.getByRole("log")).not.toContainText("Offline");
  await whisper(ana, "cy", "Ready");
  await expect(cy.getByRole("log")).toContainText("Ready");
  await expect(cy.getByRole("log")).not.toContainText(/Offline|Online/);
});

test("markup in chat is displayed as text", async ({ page }) => {
  const text = "<img src=x onerror=window.__xss=1>";
  await signIn(page, "cy");
  await join(page);
  await say(page, text);
  const log = page.getByRole("log");
  await expect(log).toContainText(text);
  await expect(log.locator("img")).toHaveCount(0);
  expect(await page.evaluate(() => Reflect.get(window, "__xss"))).toBeUndefined();
});

test("the log keeps the latest 200 messages", async ({ page }) => {
  await signIn(page, "ana");
  await join(page);
  const log = page.getByRole("log");
  await log.evaluate((element) => {
    for (let index = 1; index <= 199; index++) {
      const entry = document.createElement("p");
      entry.textContent = String(index);
      element.append(entry);
    }
  });
  await say(page, "Room entry");
  const entries = log.locator("p");
  await expect(entries.last()).toContainText("Room entry");
  await expect(entries).toHaveCount(200);
  await whisper(page, "ana", "Newest entry");
  await expect(entries.last()).toContainText("Newest entry");
  await expect(entries).toHaveCount(200);
  await expect(entries.first()).toHaveText("2");
});

for (const method of ["say", "whisper"]) {
  test(`${method} delivers 500 characters and refuses 501`, async ({ page: ana, visitor }) => {
    const ben = await visitor();
    await signIn(ana, "ana");
    await signIn(ben, "ben");
    if (method === "say") {
      await join(ana);
      await join(ben);
    }
    const send = (text: string) => method === "say" ? say(ana, text) : sendWhisper(ana, "ben", text);
    await send("x".repeat(501));
    await expect(ana.getByRole("status")).toHaveText("INVALID_ARGUMENT: message exceeds 500 characters");
    const accepted = "é".repeat(500);
    await send(accepted);
    const messages = ben.getByRole("log").locator("span");
    await expect(messages.last()).toHaveText(accepted);
    await expect(messages).toHaveCount(1);
  });
}

test("join refuses an unknown room", async ({ page }) => {
  await signIn(page, "ana");
  await page.evaluate(() => document.querySelector("select")!.add(new Option("other")));
  await page.getByRole("combobox").selectOption("other");
  await page.getByRole("button", { name: "Join" }).click();
  await expect(page.getByRole("status")).toHaveText("INVALID_ARGUMENT: unknown room");
});
