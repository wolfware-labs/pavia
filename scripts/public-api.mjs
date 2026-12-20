import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

const [, , mode, work, target, output] = process.argv;
const sealed = new Map([["pavia-contract", ["MapKey", "OptionField"]]]);
const read = (file) => readFileSync(file, "utf8");
const packages = JSON.parse(read(join(work, "crates.json")));
const crates = packages.filter((entry) => entry.name);

function requireRule(ok, message) {
  if (!ok) throw new Error(message);
}

function uses(text, file) {
  const names = [];
  for (const match of text.matchAll(/\b__private\b\s*(?:::\s*(?:\{([^}]*)\}|(\w+)))?/g)) {
    for (const part of (match[1] ?? match[2] ?? "").split(",")) {
      if (part.trim() === "" && match[1]) continue;
      const name = /^\s*(\w+)(?:\s+as\s+\w+)?\s*$/.exec(part);
      requireRule(name, file + ": name each __private import explicitly");
      names.push(name[1]);
    }
  }
  return names;
}

function checkSources() {
  const page = read("docs/design/public-api.md");
  for (const { package: name, name: library } of packages) {
    const entry = library ? `[${name}](../public-api/${name}.txt)` : name;
    requireRule(page.includes(`| ${entry} |`), "missing index entry for " + name);
  }
  const consumers = new Map(crates.map(({ package: name }) => [name, new Set()]));
  const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { encoding: "utf8" });
  for (const file of files.split("\0")) {
    const readme = /(?:^|\/)README(?:\.\w+)?$/i.test(file);
    if (!readme && !/\.(?:rs|md)$/i.test(file)) continue;
    const text = read(file);
    if (!text.includes("__private")) continue;
    if (!readme && file.endsWith(".md") && !/\b__private\s*::|\buse\s+[^;]*::\s*__private\b/.test(text)) continue;
    const example = /(^|\/)examples\//.test(file);
    const doc = !file.endsWith(".rs") || /^\s*(?:\/\/[!/]|\*\s|#\!?\[doc\s*=).*__private/m.test(text);
    requireRule(!example && !doc, file + ": forbidden __private in an example or documentation");
    const owner = crates.find(({ root }) =>
      /^(?:tests\/|benches\/|src\/(?:.*\/)?tests(?:\/|\.rs$))/.test(relative(root, file)));
    if (owner) {
      for (const name of uses(text, file)) consumers.get(owner.package).add(name);
    } else {
      requireRule(!/\buse\s+[^;]*\b__private\b|\b__private\s*::\s*\w+\s*\(/.test(text),
        file + ": forbidden direct __private use");
    }
  }
  if (consumers.has("pavia-server")) {
    const expansion = read(join(work, "expanded.rs"));
    requireRule(expansion.trim(), "missing macro expansions");
    for (const name of uses(expansion, "macro expansion")) consumers.get("pavia-server").add(name);
  }
  return consumers;
}

function isHidden(item) {
  return item.attrs.some((attr) => /#\s*\[\s*doc\s*\([^)]*\bhidden\b/.test(attr.other));
}

function hiddenSignature(fn, exports) {
  if (!fn || fn.has_body || fn.generics.params.length || fn.generics.where_predicates.length) return false;
  const types = fn.sig.inputs.map(([, type]) => type);
  if (fn.sig.output) types.push(fn.sig.output);
  if (!types.some((type) => (type.borrowed_ref?.type ?? type).resolved_path)) return false;
  return types.every((type) => {
    const inner = type.borrowed_ref?.type ?? type;
    if (inner.generic === "Self") return true;
    const path = inner.resolved_path;
    return path && !path.args && path.path.includes("__private::") && exports.get(path.path.split("::").at(-1)) === path.id;
  });
}

function compilerItems(items, index, paths) {
  const generated = new Set();
  for (const item of items) {
    if (!item.attrs.includes("automatically_derived")) continue;
    const impl = item.inner.impl;
    const trait = paths[impl?.trait?.id]?.path.join("::");
    if (trait === "core::clone::TrivialClone") generated.add(item.id);
    if (trait === "core::cmp::Eq") {
      for (const id of impl.items) {
        if (index[id].name === "assert_fields_are_eq") generated.add(id);
      }
    }
  }
  return generated;
}

function* sealedTraits(crate, top, index) {
  for (const name of sealed.get(crate) ?? []) {
    const item = top.find((i) => (i.inner.use?.name ?? i.name) === name);
    const trait = index[item?.inner.use?.id ?? item?.id]?.inner.trait;
    const seal = trait?.bounds.find((b) => b.trait_bound?.trait.path === "sealed::Sealed")?.trait_bound.trait.id;
    yield { name, trait, seal };
  }
}

function reachableItems(index, root) {
  const reachable = new Set([root]);
  for (const id of reachable) {
    const inner = index[id]?.inner;
    for (const child of inner?.module?.items ?? []) reachable.add(child);
    if (inner?.use?.id != null) reachable.add(inner.use.id);
  }
  return reachable;
}

function publicPaths(crate, { index, root, paths }) {
  const reachable = reachableItems(index, root);
  const top = index[root].inner.module.items.map((id) => index[id]);
  const seals = new Set(Array.from(sealedTraits(crate, top, index), ({ seal }) => seal));
  const publicItems = new Set(reachable);
  for (const itemId of publicItems) {
    const item = index[itemId];
    if (item?.crate_id !== 0) continue;
    const [body] = Object.values(item.inner);
    const fields = body.kind?.plain?.fields ?? body.kind?.struct?.fields ?? body.kind?.tuple ?? body.fields;
    for (const children of [fields, body.variants, body.impls, body.items, body.implementations]) {
      for (const child of children ?? []) {
        if (child != null) publicItems.add(child);
      }
    }
    const pending = [item.inner];
    while (pending.length) {
      const node = pending.pop();
      if (!node || typeof node !== "object") continue;
      const id = node.resolved_path?.id;
      if (paths[id]?.crate_id === 0 && !reachable.has(id) && !seals.has(id)) {
        const name = item.name ?? item.inner.use?.name ?? item.id;
        throw new Error(crate + ": public " + name + " needs " + paths[id].path.join("::") + ", which has no public path");
      }
      for (const child of Object.values(node)) pending.push(child);
    }
  }
}

function hiddenItems(crate, { index, root, paths }, used) {
  const items = Object.values(index).filter((item) => item.crate_id === 0);
  const top = index[root].inner.module.items.map((id) => index[id]);
  const hub = top.find((item) => item.name === "__private");
  const exports = new Map();
  if (hub) {
    requireRule(isHidden(hub) && hub.inner.module, crate + ": __private must be a hidden module");
    for (const id of hub.inner.module.items) {
      const entry = index[id].inner.use;
      requireRule(entry && !entry.is_glob, crate + ": __private requires named re-exports");
      exports.set(entry.name, entry.id);
    }
  }
  const generated = compilerItems(items, index, paths);
  const methods = new Set();
  for (const { name, trait, seal } of sealedTraits(crate, top, index)) {
    const exposed = items.some(({ inner }) => inner.module?.items.includes(seal) || inner.use?.id === seal);
    requireRule(index[seal]?.inner.trait && !exposed, crate + ": expected sealed trait " + name);
    for (const id of trait.items) methods.add(id);
  }
  for (const item of items) {
    requireRule(!item.docs?.includes("__private"), crate + ": forbidden __private in documentation");
    if (!isHidden(item) || item === hub || generated.has(item.id)) continue;
    requireRule(methods.has(item.id) && hiddenSignature(item.inner.function, exports),
      crate + ": forbidden hidden item " + (item.name ?? item.inner.use?.name ?? item.id));
  }
  for (const name of used) requireRule(exports.has(name), crate + ": missing __private export " + name);
  for (const name of exports.keys()) requireRule(used.has(name), crate + ": unused __private export " + name);
  if (crate === "pavia-server") {
    for (const name of ["proto", "contract", "codec"]) {
      requireRule(top.some(({ inner }) => inner.use?.name === name && inner.use.source === "pavia_" + name),
        "missing server re-export " + name);
    }
  }
}

function listing(crate, file) {
  const text = execFileSync("cargo", ["public-api", "--color", "never", "--rustdoc-json", file], { encoding: "utf8", maxBuffer: 16 << 20 });
  const lines = text.trimEnd().split("\n").sort();
  requireRule(text.trim(), crate + ": empty public API");
  for (const line of lines) {
    requireRule(crate === "pavia-axum" || !/\baxum(?:_core)?::/.test(line), crate + ": axum in public API: " + line);
  }
  writeFileSync(join(work, "listings", crate + ".txt"), lines.join("\n") + "\n");
  console.log(crate + ": " + lines.length + " lines");
}

function check() {
  const consumers = mode === "hidden" ? checkSources() : null;
  if (!consumers) mkdirSync(join(work, "listings"));
  for (const crate of crates) {
    const file = join(output, crate.host ? "" : target, "doc", crate.name + ".json");
    const doc = JSON.parse(read(file));
    requireRule(doc.format_version === 61 && doc.index[doc.root].name === crate.name, "unexpected rustdoc JSON for " + crate.package);
    if (consumers) hiddenItems(crate.package, doc, consumers.get(crate.package));
    else {
      publicPaths(crate.package, doc);
      listing(crate.package, file);
    }
  }
}

try {
  check();
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
