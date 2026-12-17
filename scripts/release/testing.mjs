import { execFile, execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { homedir, tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";

export function runScript(script, args, options = {}) {
  const path = fileURLToPath(new URL(script, import.meta.url));
  return promisify(execFile)(process.execPath, [path, ...args], options);
}

const WORKSPACE = `[workspace]
resolver = "3"
members = ["crates/*"]
`;

const CRATE = `[package]
name = "pavia-proto"
version = "0.0.0"
edition = "2024"
description = "A crate of the throwaway repository"
license = "MIT"
`;

export function sandbox() {
  const dir = mkdtempSync(join(tmpdir(), "pavia-release-"));
  const servers = [];
  let count = 0;

  function identity(name) {
    const key = join(dir, `${name}-key`);
    const gitconfig = join(dir, `${name}-gitconfig`);
    execFileSync("ssh-keygen", ["-q", "-t", "ed25519", "-N", "", "-C", name, "-f", key]);
    writeFileSync(
      gitconfig,
      [
        "[user]",
        `  name = ${name}`,
        `  email = ${name}@example.com`,
        `  signingkey = ${key}.pub`,
        "[gpg]",
        "  format = ssh",
        "[commit]",
        "  gpgsign = true",
        "[tag]",
        "  gpgSign = true",
        "[init]",
        "  defaultBranch = main",
        "",
      ].join("\n"),
    );
    return {
      env: {
        PATH: process.env.PATH,
        HOME: dir,
        GIT_CONFIG_GLOBAL: gitconfig,
        GIT_CONFIG_NOSYSTEM: "1",
        PAVIA_CRATES_API: "http://127.0.0.1:9",
        PAVIA_CRATES_INDEX: "http://127.0.0.1:9",
        PAVIA_NPM_REGISTRY: "http://127.0.0.1:9",
        RUSTUP_HOME: process.env.RUSTUP_HOME ?? join(homedir(), ".rustup"),
        CARGO_HOME: process.env.CARGO_HOME ?? join(homedir(), ".cargo"),
      },
      signer: `${name}@example.com namespaces="git" ${readFileSync(`${key}.pub`, "utf8").trim()}`,
    };
  }

  function repository(env) {
    count += 1;
    const origin = join(dir, `origin-${count}.git`);
    const cwd = join(dir, `repo-${count}`);
    execFileSync("git", ["init", "-q", "--bare", origin], { env });
    execFileSync("git", ["init", "-q", cwd], { env });
    const git = (...args) => execFileSync("git", args, { cwd, env, encoding: "utf8" });
    git("remote", "add", "origin", pathToFileURL(origin).href);
    const repo = {
      cwd,
      origin,
      env,
      git,
      write(path, text) {
        mkdirSync(dirname(join(cwd, path)), { recursive: true });
        writeFileSync(join(cwd, path), text);
        git("add", "--", path);
        return repo;
      },
      commit(message) {
        git("commit", "-q", "--allow-empty", "-m", message);
        return repo;
      },
      tag(name, message = `${name}\n`) {
        git("tag", "-s", "--cleanup=verbatim", "-m", message, name);
        return repo;
      },
      push(branch = "main") {
        git("push", "-q", "origin", branch, "--tags");
        return repo;
      },
      head() {
        return git("rev-parse", "HEAD").trim();
      },
      async run(script, ...args) {
        const { stdout } = await runScript(script, args, { cwd, env });
        return stdout;
      },
    };
    repo.write("Cargo.toml", WORKSPACE);
    repo.write("crates/pavia-proto/Cargo.toml", CRATE);
    repo.write("crates/pavia-proto/src/lib.rs", "");
    return repo.commit("chore: start");
  }

  async function registry(errors = {}, owners = ["santoro-mariano"]) {
    const published = new Set();
    const releases = new Set();
    const server = createServer((request, response) => {
      const send = (status, body = "") => {
        response.writeHead(status, { "content-type": "application/json" });
        response.end(body);
      };
      if (Object.hasOwn(errors, request.url)) return send(errors[request.url]);
      if (request.url.startsWith("/repos/pavia-test/pavia/releases/tags/v")) {
        const tag = request.url.split("/").at(-1);
        if (request.method !== "GET" || request.headers.authorization !== "Bearer fixture") return send(403);
        return releases.has(tag.slice(1)) ? send(200, JSON.stringify({ tag_name: tag })) : send(404);
      }
      if (published.size === 0) {
        return send(404);
      }
      if (request.url === "/crates/pavia-proto/owners") {
        return send(200, JSON.stringify({ users: owners.map((login) => ({ login })) }));
      }
      if (request.url === "/pa/vi/pavia-proto") {
        return send(
          200,
          [...published].map((vers) => JSON.stringify({ name: "pavia-proto", vers, yanked: false })).join("\n") + "\n",
        );
      }
      const versionPath = "/@pavia%2fclient/";
      if (request.url.startsWith(versionPath)) {
        const version = request.url.slice(versionPath.length);
        if (published.has(version)) return send(200, JSON.stringify({ name: "@pavia/client", version }));
      }
      return send(404);
    });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    servers.push(server);
    const url = `http://127.0.0.1:${server.address().port}`;
    return {
      url,
      env: {
        PAVIA_CRATES_API: url,
        PAVIA_CRATES_INDEX: url,
        PAVIA_NPM_REGISTRY: url,
        GITHUB_API_URL: url,
        GITHUB_REPOSITORY: "pavia-test/pavia",
        GH_TOKEN: "fixture",
      },
      release(...versions) {
        for (const version of versions) releases.add(version);
      },
      publish(...versions) {
        for (const version of versions) {
          published.add(version);
        }
      },
    };
  }

  return {
    dir,
    identity,
    repository,
    registry,
    async cleanup() {
      await Promise.all(
        servers.map((server) => {
          server.closeAllConnections();
          return new Promise((resolve) => server.close(resolve));
        }),
      );
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

export function writeTag(repo, name, commit) {
  const object = `object ${commit}\ntype commit\ntag ${name}\n` +
    "tagger release <release@example.com> 0 +0000\n\nunsigned\n";
  return execFileSync("git", ["hash-object", "-t", "tag", "-w", "--stdin"], {
    cwd: repo.cwd,
    env: repo.env,
    input: object,
    encoding: "utf8",
  }).trim();
}
