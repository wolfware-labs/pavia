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
  return JSON.parse(output).packages.map(({ name, publish, dependencies }) => ({
    name,
    publishable: publish === null || publish.length > 0,
    dependencies: dependencies
      .filter((dep) => dep.path && (dep.kind !== "dev" || dep.req !== "*"))
      .map((dep) => dep.name),
  }));
}

export function publishOrder(members) {
  const pending = new Map(members.filter((member) => member.publishable)
    .map(({ name, dependencies }) => [name, dependencies]));
  const ordered = [];
  while (pending.size) {
    const next = [...pending].find(([, dependencies]) => dependencies.every((name) => !pending.has(name)));
    if (!next) throw new CargoMetadataError(`dependency cycle among ${[...pending.keys()].join(", ")}`);
    const [name] = next;
    ordered.push(name);
    pending.delete(name);
  }
  return ordered;
}
