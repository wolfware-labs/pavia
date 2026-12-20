import { defineConfig, mergeConfig } from "vite";
import { clientSource } from "../../../clients/typescript/client-source.mjs";

export default defineConfig(mergeConfig(clientSource, {}));
