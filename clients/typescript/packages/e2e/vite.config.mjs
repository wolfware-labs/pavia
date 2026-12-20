import { defineConfig, mergeConfig } from "vite";
import { clientSource } from "../../client-source.mjs";

export default defineConfig(mergeConfig(clientSource, {}));
