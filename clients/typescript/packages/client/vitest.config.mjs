import { defineProject, mergeConfig } from "vitest/config";
import { clientSource } from "../../client-source.mjs";

export default defineProject(mergeConfig(clientSource, {
  test: {
    benchmark: { suppressExportGetterWarnings: true },
  },
}));
