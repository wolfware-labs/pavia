import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    projects: ["packages/*", "../../examples/*/web"],
    passWithNoTests: true,
    coverage: {
      provider: "v8",
      reporter: ["lcovonly"],
      reportsDirectory: "coverage",
      include: ["packages/client/src/**/*.ts"],
    },
  },
});
