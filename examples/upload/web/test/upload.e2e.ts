import { Buffer } from "node:buffer";
import { request } from "node:http";
import process from "node:process";
import { expect, test, type Page } from "@playwright/test";

function pageUrl(): string {
  const url = process.env["PAVIA_UPLOAD_URL"];
  if (!url) throw new Error("The upload server did not print its URL");
  return url;
}

async function upload(page: Page, size: number): Promise<void> {
  await page.goto(pageUrl());
  await page.getByLabel("Choose a file").setInputFiles({
    name: "sample.bin",
    mimeType: "application/octet-stream",
    buffer: Buffer.alloc(size, 23),
  });
  await page.getByRole("button", { name: "Upload" }).click();
}

test("an empty file returns zero bytes", async ({ page }) => {
  await upload(page, 0);
  await expect(page.getByRole("status")).toHaveText("0 bytes received", { timeout: 30_000 });
});

test("the server counts all 5 MiB", async ({ page }) => {
  await upload(page, 5_242_880);
  await expect(page.getByRole("status")).toHaveText("5242880 bytes received", { timeout: 30_000 });
});

test("the server refuses more than 8 MiB", async ({ page }) => {
  await upload(page, 8_454_144);
  await expect(page.getByRole("status")).toHaveText("RESOURCE_EXHAUSTED: upload exceeds 8 MiB", {
    timeout: 30_000,
  });
});

test("an upgrade from another origin gets 403", async () => {
  const status = await new Promise<number | undefined>((resolve, reject) => {
    const upgrade = request(new URL("/rt", pageUrl()), {
      headers: {
        Connection: "Upgrade",
        Upgrade: "websocket",
        "Sec-WebSocket-Version": "13",
        "Sec-WebSocket-Key": "dGhlIHNhbXBsZSBub25jZQ==",
        "Sec-WebSocket-Protocol": "pavia.1",
        Origin: "http://evil.example",
      },
    });
    upgrade.on("response", (response) => {
      response.resume();
      resolve(response.statusCode);
    });
    upgrade.on("upgrade", (response, socket) => {
      socket.destroy();
      resolve(response.statusCode);
    });
    upgrade.on("error", reject);
    upgrade.end();
  });
  expect(status).toBe(403);
});
