import { scenario } from "./levels.js";

// @ts-expect-error Only report levels can label a browser scenario.
scenario("x", "Cor");
