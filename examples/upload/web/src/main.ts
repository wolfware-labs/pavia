import { connect, StatusCode, StatusError } from "@pavia/client";
import { chunks } from "./chunks.js";
import { FilesClient } from "./contract.js";

const form = document.querySelector("form")!;
const fileInput = document.querySelector("input")!;
const submit = document.querySelector("button")!;
const result = document.querySelector("output")!;

async function upload(file: File): Promise<bigint> {
  const url = new URL("/rt", location.href);
  url.protocol = location.protocol === "https:" ? "wss:" : "ws:";
  const connection = await connect(url, { codecs: ["cbor"], caps: ["streams"] });
  try {
    return await new FilesClient(connection).upload(chunks(file));
  } finally {
    await connection.close();
  }
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const file = fileInput.files?.[0];
  if (!file || submit.disabled) return;
  submit.disabled = true;
  fileInput.disabled = true;
  result.textContent = "Uploading…";
  try {
    const bytes = await upload(file);
    result.textContent = `${bytes} bytes received`;
  } catch (error) {
    if (error instanceof StatusError) {
      const status = Object.entries(StatusCode).find(([, code]) => code === error.code);
      result.textContent = `${status?.[0] ?? "UNKNOWN"}: ${error.message}`;
    } else {
      result.textContent = "Upload failed. Check the connection and try again.";
    }
  } finally {
    submit.disabled = false;
    fileInput.disabled = false;
  }
});
