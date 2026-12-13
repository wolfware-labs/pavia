import process from "node:process";
import { expect, test as base, type Locator, type Page } from "@playwright/test";

export const test = base.extend<{ pageErrors: undefined }>({
  pageErrors: [
    async ({ page }, use) => {
      const errors: string[] = [];
      page.on("pageerror", (error) => errors.push(error.message));
      await use(undefined);
      expect(errors).toEqual([]);
    },
    { auto: true },
  ],
});

export { expect };

export async function openDemo(page: Page): Promise<void> {
  const url = process.env["PAVIA_DEMO_PAGE_URL"];
  if (url === undefined || url === "") {
    throw new Error("PAVIA_DEMO_PAGE_URL is not set: the web server of playwright.config.mjs prints it");
  }
  await page.goto(url);
}

export function panel(page: Page, title: string): Locator {
  return page.getByRole("region", { name: title });
}

export function frames(section: Locator): Locator {
  return section.getByRole("list", { name: "Frames" }).getByRole("listitem");
}
