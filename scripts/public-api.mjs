import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";

const [, , mode, work, target, output, nightly] = process.argv;
const sealed = new Map([["pavia-contract", ["MapKey", "OptionField"]]]);
const sealedPublic = new Map([["pavia-server", [
  { module: "websocket", name: "Accept", bound: "sealed::Sealed", args: "none" },
  { module: "service", name: "NotifyTarget", source: "proxy", bound: "sealed::Notify", args: "sent", method: "send_notification" },
  { module: "service", name: "CallTarget", source: "proxy", bound: "sealed::Call", args: "none", method: "send_call" },
]]]);
const sealedHub = new Map([
  ["pavia-contract", ["FieldTable", "VariantTable"]],
  ["pavia-server", ["Settle", "Context", "Failure", "Input", "Output"]],
]);
const macroImplemented = new Map([["pavia-server", [["service", "Service"]]]]);
const lockstep = new Map([["pavia-codec", ["pavia-contract"]]]);
const read = (file) => readFileSync(file, "utf8");

function requireRule(ok, message) {
  if (!ok) throw new Error(message);
}

function dependencyName(owner, name) {
  const matches = owner.dependencies.filter((dep) => (dep.rename ?? dep.name).replaceAll("-", "_") === name);
  const owners = new Set(matches.map((dep) => dep.name));
  return owners.size === 1 ? matches[0].name : undefined;
}

function lockstepPin(owner, name, version) {
  const entries = owner.dependencies.filter((dep) => dep.name === name);
  return version && entries.length && entries.every(({ req }) => req === "=" + version);
}

function resolveCrate(owner, name) {
  if (name === "crate" || name === owner.name.replaceAll("-", "_")) return owner.name;
  return dependencyName(owner, name);
}

function imports(text, file) {
  const names = text.split(",");
  if (names.at(-1).trim() === "") names.pop();
  requireRule(names.length, file + ": empty __private import");
  return names.map((part) => {
    requireRule(part.trim() !== "*", file + ": forbidden __private glob import");
    const name = /^\s*([a-zA-Z_]\w*)(?:\s+as\s+[a-zA-Z_]\w*)?\s*$/.exec(part);
    requireRule(name && name[1] !== "self", file + ": invalid __private import name");
    return name[1];
  });
}

function rustCode(text, file) {
  const opener = /\/\/|\/\*|(?<!\w)[bc]?r(#*)"|["']/g;
  const unterminated = file + ": unterminated Rust comment or literal";
  const docs = [];
  const parts = [];
  let cursor = 0;
  let prefix = "";
  for (let match; (match = opener.exec(text));) {
    const [token, hashes] = match;
    const start = match.index;
    const body = opener.lastIndex;
    let end = body;
    let doc = false;
    if (token === "//") {
      end = text.indexOf("\n", body);
      if (end < 0) end = text.length;
      doc = text.startsWith("//!", start) || (text.startsWith("///", start) && !text.startsWith("////", start));
    } else if (token === "/*") {
      let depth = 1;
      while (depth && end < text.length) {
        if (text.startsWith("/*", end)) {
          depth++;
          end += 2;
        } else if (text.startsWith("*/", end)) {
          depth--;
          end += 2;
        } else {
          end++;
        }
      }
      requireRule(!depth, unterminated);
      doc = text.startsWith("/*!", start) ||
        (text.startsWith("/**", start) && !text.startsWith("/***", start) && !text.startsWith("/**/", start));
    } else if (token === "'") {
      if (text[body] === "\\") {
        end = text.indexOf("'", body + 2);
        requireRule(end >= 0, unterminated);
      } else {
        end += text.codePointAt(body) > 0xffff ? 2 : 1;
        if (text[end] !== "'") continue;
      }
      end++;
    } else if (hashes !== undefined) {
      const close = '"' + hashes;
      end = text.indexOf(close, body);
      requireRule(end >= 0, unterminated);
      end += close.length;
    } else {
      while (end < text.length && text[end] !== '"') end += text[end] === "\\" ? 2 : 1;
      requireRule(end < text.length, unterminated);
      end++;
    }

    const before = text.slice(cursor, start);
    const blank = text.slice(start, end).replace(/[^\n]/g, " ");
    parts.push(before, blank);
    prefix += before;
    if (token === "//" || token === "/*") {
      if (doc) docs.push(text.slice(body + 1, token === "//" ? end : end - 2));
      prefix += " ";
    } else {
      if (token !== "'" && /\bdoc\s*=\s*$/.test(prefix)) {
        docs.push(text.slice(body, end - 1 - (hashes?.length ?? 0)));
      }
      prefix = "";
    }
    cursor = end;
    opener.lastIndex = end;
  }
  parts.push(text.slice(cursor));
  return { code: parts.join(""), docs };
}

function lockstepFile(path) {
  return path.startsWith("src/") || path.startsWith("tests/");
}

function uses(text, file, owner, hubs, expansion = false) {
  const path = relative(owner.root, file);
  const direct = !expansion && /^(tests\/|benches\/|src\/(?:.*\/)?tests(?:\/|\.rs$))/.test(path);
  for (const token of text.matchAll(/\b__private\b/g)) {
    const before = text.slice(0, token.index);
    const after = text.slice(token.index + token[0].length);
    if (!expansion && /\bpub\s+mod\s+$/.test(before) && /^\s*[{;]/.test(after)) {
      const hub = hubs.get(owner.name);
      requireRule(hub && owner.library === resolve(file) && !hub.defined, file + ": expected one crate-root __private");
      hub.defined = true;
      continue;
    }
    const prefix = /(?:\b(use)\s+)?(?:(?<![\w:])::\s*)?\b([a-zA-Z_]\w*)\s*::\s*(?:(contract)\s*::\s*)?$/.exec(before);
    const qualified = prefix && !/::\s*$/.test(before.slice(0, prefix.index));
    const name = qualified && (prefix[3] ? "pavia-contract" : resolveCrate(owner, prefix[2]));
    const sibling = !expansion && qualified && !prefix[3] && lockstepFile(path)
      && lockstep.get(owner.name)?.includes(name);
    requireRule(direct || expansion || sibling, file + ": forbidden direct __private use");
    requireRule(qualified && (!prefix[3] || (expansion && dependencyName(owner, prefix[2]) === "pavia-server")),
      file + ": qualify the __private module");
    requireRule(name, file + ": unknown or ambiguous __private owner " + prefix[2]);
    requireRule(expansion || name === owner.name || sibling,
      file + ": " + owner.name + " cannot use " + name + "'s __private");
    const hub = hubs.get(name);
    requireRule(hub, file + ": unknown __private library " + name);
    if (sibling) {
      requireRule(lockstepPin(owner, name, hub.version),
        file + ": " + owner.name + " needs an exact version requirement on " + name + " to use its __private");
    }
    const suffix = prefix[1]
      ? /^\s*::\s*(?:\{([^{}]*)\}|([^;{}]+))\s*;/.exec(after)
      : /^\s*::\s*([a-zA-Z_]\w*)\b/.exec(after);
    requireRule(suffix, file + ": name each __private import explicitly");
    for (const entry of imports(suffix[1] ?? suffix[2], file)) hub.used.add(entry);
  }
}

function expandFixtures(members, hubs) {
  for (const fixture of members) {
    if (!fixture.library || !fixture.root.startsWith(resolve("crates/pavia-macros/tests") + "/")) continue;
    const args = ["+" + nightly, "rustc", "--locked", "--target", target, "--lib", "-p", fixture.name, "--",
      "-Zunpretty=expanded"];
    const text = execFileSync("cargo", args, { encoding: "utf8", maxBuffer: 16 << 20 });
    requireRule(text.trim(), fixture.name + ": empty macro expansion");
    for (const dependency of fixture.dependencies) {
      const hub = hubs.get(dependency.name);
      if (hub) hub.expanded = true;
    }
    const file = fixture.name + " expansion";
    uses(rustCode(text, file).code, file, fixture, hubs, true);
  }
}

function checkSources(packages, crates) {
  const page = read("docs/design/public-api.md");
  for (const { package: name, name: library } of packages) {
    const entry = library ? "[" + name + "](../public-api/" + name + ".txt)" : name;
    requireRule(page.includes("| " + entry + " |"), "missing index entry for " + name);
  }
  const hubs = new Map(crates.map(({ package: name, version }) =>
    [name, { version, used: new Set(), defined: false, expanded: false }]));
  const members = JSON.parse(read(join(work, "members.json"))).sort((a, b) => b.root.length - a.root.length);
  const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { encoding: "utf8" });
  for (const file of files.split("\0")) {
    const readme = /(?:^|\/)README(?:\.\w+)?$/i.test(file);
    if (!readme && !/\.(?:rs|md)$/i.test(file)) continue;
    const text = read(file);
    if (!/\b__private\b/.test(text)) continue;
    if (!readme && file.endsWith(".md") && !/\b__private\s*::|\buse\s+[^;]*::\s*__private\b/.test(text)) continue;
    requireRule(!/(^|\/)examples\//.test(file), file + ": forbidden __private in an example");
    requireRule(file.endsWith(".rs"), file + ": forbidden __private in documentation");
    const { code, docs } = rustCode(text, file);
    requireRule(!docs.some((doc) => doc.includes("__private")), file + ": forbidden __private in Rust docs");
    if (!/\b__private\b/.test(code)) continue;
    const owner = members.find(({ root }) => resolve(file).startsWith(root + "/"));
    requireRule(owner, file + ": no workspace owner for __private");
    uses(code, file, owner, hubs);
  }
  expandFixtures(members, hubs);
  return hubs;
}

function isHidden(item) {
  return item.attrs.some((attr) => /#\s*\[\s*doc\s*\([^)]*\bhidden\b/.test(attr.other));
}

function hiddenSignature(fn, exported, visible) {
  if (fn?.has_body !== false || fn.generics.params.length || fn.generics.where_predicates.length) return false;
  const types = fn.sig.inputs.map(([, type]) => type);
  if (fn.sig.output) types.push(fn.sig.output);
  let privateType = false;
  for (const type of types) {
    if (type.borrowed_ref?.lifetime) return false;
    const inner = type.borrowed_ref?.type ?? type;
    if (inner.generic === "Self") continue;
    const path = inner.resolved_path;
    if (path?.id == null || path.args || !exported.has(path.id)) return false;
    if (!visible.has(path.id)) privateType = true;
  }
  return privateType;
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

function publicSeal(item, { bound, method, args }, owner, index, paths) {
  const seal = item?.inner.trait?.bounds.find((b) => b.trait_bound?.trait.path === bound)?.trait_bound.trait;
  if (!seal || paths[seal.id]?.path.join("::") !== owner + "::" + bound) return;
  if (args === "sent") {
    const list = seal.args?.angle_bracketed;
    const sent = list?.args[0]?.type?.qualified_path;
    if (list?.args.length !== 1 || list.constraints.length || sent?.name !== "Sent" ||
      sent.self_type.generic !== "Self" || sent.trait?.id !== item.id) return;
  } else if (args !== "none" || seal.args) return;
  if (method && !index[seal.id]?.inner.trait?.items.some((id) =>
    index[id]?.name === method && index[id].inner.function?.has_body === false)) return;
  return seal.id;
}

function* sealedTraits(crate, top, index, paths, exports) {
  const ids = new Map();
  for (const name of sealed.get(crate) ?? []) {
    const item = top.find((i) => (i.inner.use?.name ?? i.name) === name);
    ids.set(name, item?.inner.use?.id ?? item?.id);
  }
  for (const rule of sealedPublic.get(crate) ?? []) {
    const { module, name, source } = rule;
    const parent = top.find((item) => item.name === module && item.inner.module);
    const entry = parent?.inner.module.items.map((id) => index[id]).find((i) => (i.inner.use?.name ?? i.name) === name);
    const item = source ? index[entry?.inner.use?.id] : entry;
    const owner = [crate.replaceAll("-", "_"), module, source].filter(Boolean).join("::");
    const visible = parent?.visibility === "public" && !isHidden(parent) &&
      entry?.visibility === "public" && !isHidden(entry) && item?.visibility === "public" && !isHidden(item) &&
      item.crate_id === 0 && paths[item.id]?.path.join("::") === owner + "::" + name;
    const seal = visible ? publicSeal(item, rule, owner, index, paths) : undefined;
    yield { name: module + "::" + name, id: item?.id, trait: item?.inner.trait, seal };
  }
  if (exports) {
    for (const name of sealedHub.get(crate) ?? []) ids.set(name, exports.get(name));
  }
  for (const [name, id] of ids) {
    const item = index[id];
    const trait = item?.crate_id === 0 && item.name === name ? item.inner.trait : undefined;
    const seal = trait?.bounds.find((b) => b.trait_bound?.trait.path === "sealed::Sealed")?.trait_bound.trait.id;
    yield { name, id, trait, seal };
  }
}

function* macroMethods(crate, top, index, exports) {
  for (const [module, name] of macroImplemented.get(crate) ?? []) {
    const message = crate + ": expected macro-implemented trait " + module + "::" + name;
    const parent = top.find((item) => item.name === module && item.inner.module);
    const item = index[exports.get(name)];
    const trait = item?.inner.trait;
    requireRule(parent?.visibility === "public" && !isHidden(parent) && trait && item.crate_id === 0 &&
      item.name === name && item.visibility === "public" && !isHidden(item) &&
      parent.inner.module.items.includes(item.id), message);
    let required = false;
    for (const id of trait.items) {
      const member = index[id];
      if (member && isHidden(member)) {
        required = true;
        yield id;
      } else {
        requireRule(member?.inner.function?.has_body === true || member?.inner.assoc_const?.value != null ||
          member?.inner.assoc_type?.type != null, message);
      }
    }
    requireRule(required, message);
  }
}

function reachableItems(index, root, skip) {
  const reachable = new Set([root]);
  for (const id of reachable) {
    if (id === skip) continue;
    const inner = index[id]?.inner;
    for (const child of inner?.module?.items ?? []) reachable.add(child);
    if (inner?.use?.id != null) reachable.add(inner.use.id);
  }
  return reachable;
}

function publicPaths(crate, { index, root, paths }) {
  const reachable = reachableItems(index, root);
  const top = index[root].inner.module.items.map((id) => index[id]);
  const seals = new Set(Array.from(sealedTraits(crate, top, index, paths), ({ seal }) => seal));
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
      const { id } = node;
      if (typeof node.path === "string" && id != null && paths[id]?.crate_id === 0 && !reachable.has(id) && !seals.has(id)) {
        const name = item.name ?? item.inner.use?.name ?? item.id;
        throw new Error(crate + ": public " + name + " needs " + paths[id].path.join("::") + ", which has no public path");
      }
      for (const child of Object.values(node)) pending.push(child);
    }
  }
}

function hiddenItems(crate, { index, root, paths }, { used, defined, expanded }) {
  const items = Object.values(index).filter((item) => item.crate_id === 0);
  const top = index[root].inner.module.items.map((id) => index[id]);
  const hub = top.find((item) => item.name === "__private");
  const exports = new Map();
  requireRule(!defined || hub, crate + ": __private must be at the crate root");
  if (hub) {
    requireRule(expanded, crate + ": missing macro expansions");
    requireRule(isHidden(hub) && hub.inner.module, crate + ": __private must be a hidden module");
    for (const id of hub.inner.module.items) {
      const entry = index[id].inner.use;
      requireRule(entry && !entry.is_glob, crate + ": __private requires named re-exports");
      exports.set(entry.name, entry.id);
    }
  }
  const generated = compilerItems(items, index, paths);
  const methods = new Set(macroMethods(crate, top, index, exports));
  const visible = reachableItems(index, root, hub?.id);
  const exported = new Set(exports.values());
  const hubTraits = new Set();
  for (const { name, id, trait, seal } of sealedTraits(crate, top, index, paths, exports)) {
    const exposed = items.some(({ inner }) => inner.module?.items.includes(seal) || inner.use?.id === seal);
    requireRule(index[seal]?.crate_id === 0 && index[seal].inner.trait && !exposed,
      crate + ": expected sealed trait " + name);
    if (sealedHub.get(crate)?.includes(name)) {
      requireRule(!visible.has(id), crate + ": expected sealed trait " + name + " only in __private");
      hubTraits.add(id);
    }
    for (const method of trait.items) methods.add(method);
  }
  for (const item of items) {
    requireRule(!item.docs?.includes("__private"), crate + ": forbidden __private in documentation");
    if (!isHidden(item) || item === hub || hubTraits.has(item.id) || generated.has(item.id)) continue;
    requireRule(methods.has(item.id) && hiddenSignature(item.inner.function, exported, visible),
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
  const args = ["public-api", "--color", "never", "--rustdoc-json", file];
  const text = execFileSync("cargo", args, { encoding: "utf8", maxBuffer: 16 << 20 });
  const lines = text.trimEnd().split("\n").sort();
  requireRule(text.trim(), crate + ": empty public API");
  for (const line of lines) {
    requireRule(crate === "pavia-axum" || !/\baxum(?:_core)?::/.test(line), crate + ": axum in public API: " + line);
  }
  writeFileSync(join(work, "listings", crate + ".txt"), lines.join("\n") + "\n");
  console.log(crate + ": " + lines.length + " lines");
}

function rustdoc(crate) {
  const file = join(output, crate.host ? "" : target, "doc", crate.name + ".json");
  const doc = JSON.parse(read(file));
  requireRule(doc.format_version === 61, "unexpected rustdoc format for " + crate.package);
  requireRule(doc.index[doc.root]?.name === crate.name, "unexpected rustdoc root for " + crate.package);
  return { file, doc };
}

function checkHidden(crates, packages) {
  const hubs = checkSources(packages, crates);
  for (const crate of crates) {
    hiddenItems(crate.package, rustdoc(crate).doc, hubs.get(crate.package));
  }
}

function checkListings(crates) {
  mkdirSync(join(work, "listings"));
  for (const crate of crates) {
    const { file, doc } = rustdoc(crate);
    publicPaths(crate.package, doc);
    listing(crate.package, file);
  }
}

try {
  requireRule(mode === "hidden" || mode === "public", "unknown public API pass " + mode);
  const packages = JSON.parse(read(join(work, "crates.json")));
  const crates = packages.filter((entry) => entry.name);
  if (mode === "hidden") checkHidden(crates, packages);
  else checkListings(crates);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
