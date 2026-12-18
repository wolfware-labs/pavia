import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";

export default defineConfig({
  resolve: {
    alias: {
      "@pavia/client": fileURLToPath(
        new URL("../../../clients/typescript/packages/client/src/index.ts", import.meta.url),
      ),
    },
  },
});
