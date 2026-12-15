import { execFileSync } from "node:child_process";

const METADATA_MAX_BYTES = 64 * 1024 * 1024;

export class CargoMetadataError extends Error {
  name = "CargoMetadataError";
}

export function workspaceMembers(cwd, env = process.env) {
  let output;
  try {
    output = execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
      cwd,
      env,
      encoding: "utf8",
      maxBuffer: METADATA_MAX_BYTES,
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    throw new CargoMetadataError(`cargo metadata failed:\n${error.stderr ?? error.message}`, { cause: error });
  }
  return JSON.parse(output).packages.map(({ name, publish }) => ({
    name,
    publishable: publish === null || publish.length > 0,
  }));
}
