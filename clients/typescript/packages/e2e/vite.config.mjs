import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";

export default defineConfig({
  resolve: {
    alias: { "@pavia/client": fileURLToPath(new URL("../client/src/index.ts", import.meta.url)) },
  },
});
