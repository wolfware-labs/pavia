import { execFileSync } from "node:child_process";
import { lstatSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(import.meta.dirname, "..");
const implementations = ["rust-server", "typescript-client"];
const codecs = ["cbor", "json"];
const engines = ["chromium", "firefox", "webkit"];
const reportLevels = ["Core", "Streaming", "Server calls"];
const slug = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const text = (s) => typeof s === "string" && s.length > 0;
const positive = (n) => Number.isSafeInteger(n) && n > 0;
const json = (obj) => JSON.stringify(obj, null, 2) + "\n";
const key = ({ implementation, level, binding, codec }) => [implementation, level, binding, codec].join("/");
const issueLink = (issue) => "[#" + issue + "](https://github.com/wolfware-labs/pavia/issues/" + issue + ")";

function requireRule(ok, message) {
  if (!ok) throw new Error(message);
}

function fields(obj, names) {
  requireRule(obj && typeof obj === "object" && !Array.isArray(obj) &&
    Object.keys(obj).length === names.length && names.every((name) => Object.hasOwn(obj, name)),
  "expected fields " + names.join(", "));
}

function rows(obj, name) {
  fields(obj, ["version", name]);
  requireRule(obj.version === 1 && Array.isArray(obj[name]), "invalid " + name + " document");
  return obj[name];
}

function indexBy(items, identity, label) {
  const index = new Map();
  for (const item of items) {
    const id = identity(item);
    requireRule(!index.has(id), "duplicate " + label + " " + id);
    index.set(id, item);
  }
  return index;
}

function compare(expected, actual, missing, extra) {
  const errors = [];
  for (const id of expected.keys()) if (!actual.has(id)) errors.push(missing + " " + id);
  for (const id of actual.keys()) if (!expected.has(id)) errors.push(extra + " " + id);
  requireRule(!errors.length, errors.join("\n"));
}

function checkAxes({ levels, binding, codec }, domain, id) {
  requireRule(Array.isArray(levels) && levels.length && levels.every((tag) => domain.includes(tag)) &&
    new Set(levels).size === levels.length, "invalid levels on " + id);
  requireRule(["ws", "wt", "any"].includes(binding) && codecs.includes(codec), "invalid axes on " + id);
}

export function expectedCases(groups, levels) {
  const inventory = { server: new Map(), client: new Map(), outside: new Map() };
  const ids = new Set();
  for (const [file, group] of Object.entries(groups)) {
    const runner = Object.hasOwn(group, "runner") ? group.runner : "server";
    requireRule(text(group.group) && slug.test(group.group) && file === group.group + ".json" &&
      ["client", "server"].includes(runner) && Array.isArray(group.cases) && group.cases.length,
    "invalid group " + file);
    for (const item of group.cases) {
      const id = "scripts/" + file + "#" + item.id;
      requireRule(text(item.id) && slug.test(item.id) && !ids.has(item.id), "invalid or duplicate id " + id);
      ids.add(item.id);
      checkAxes(item, levels, id);
      requireRule(Array.isArray(item.spec) && item.spec.length && item.spec.every(text) &&
        Array.isArray(item.steps) && item.steps.length, "missing spec or steps on " + id);
      if (item.binding === "wt" || !item.levels.some((tag) => reportLevels.includes(tag))) {
        inventory.outside.set(id, runner);
      } else {
        inventory[runner].set(id, { ...item, id, binding: "ws" });
      }
    }
  }
  requireRule(ids.size, "empty script inventory");
  return inventory;
}

function knownFailures(source, expected) {
  const failures = rows(JSON.parse(source), "failures");
  let previous = "";
  const ordered = failures.map(({ id, step, verb, cause, issue }) => {
    const command = expected.get(id)?.steps[step - 1];
    requireRule(text(id) && id > previous && positive(step) && text(verb) && command &&
      Object.hasOwn(command, verb) && text(cause) && positive(issue), "invalid known failure " + id);
    previous = id;
    return { id, step, verb, cause, issue };
  });
  requireRule(source === json({ version: 1, failures: ordered }), "noncanonical known failures");
  return indexBy(ordered, (row) => row.id, "failure");
}

function record(item, runner, status, details = {}) {
  const { id, binding, codec, levels } = item;
  return { id, runner, binding, codec, levels, status, ...details };
}

function serverResults(report, expected, source) {
  const known = knownFailures(source, expected);
  const actual = indexBy(rows(report, "cases"), (row) => row.id, "server result");
  compare(expected, actual, "missing server result", "unknown server result");
  const failures = new Map();
  const records = [];
  for (const [id, item] of expected) {
    const row = actual.get(id);
    requireRule(row.binding === item.binding && row.codec === item.codec, "server axes differ for " + id);
    const base = ["id", "binding", "codec", "status"];
    if (row.status === "passed") {
      fields(row, base);
      records.push(record(item, "server", row.status));
    } else {
      requireRule(row.status === "failed", "invalid or skipped server result " + id);
      fields(row, [...base, "step", "verb", "message"]);
      failures.set(id, row);
    }
  }
  compare(known, failures, "stale known failure", "unlisted failure");
  for (const [id, { step, verb, message }] of failures) {
    const pin = known.get(id);
    requireRule(step === pin.step && verb === pin.verb && message === pin.cause, "changed failure " + id);
    records.push(record(expected.get(id), "server", "failed", { step, verb, message, issue: pin.issue }));
  }
  return records;
}

export function clientResults(report, { client: expected, outside }) {
  const file = report.testResults[0];
  requireRule(report.success === true && report.testResults.length === 1 &&
    file.name === join(root, "clients/typescript/packages/client/test/conformance.test.ts") && file.status === "passed",
  "expected one successful Vitest conformance file");
  const assertions = file.assertionResults;
  requireRule(Array.isArray(assertions) && report.numTotalTests === assertions.length &&
    report.numPassedTests === assertions.length && report.numFailedTests === 0 &&
    report.numPendingTests === 0 && report.numTodoTests === 0, "inconsistent Vitest totals");
  const direct = [];
  for (const row of assertions) {
    requireRule(row.status === "passed" && Array.isArray(row.failureMessages) && !row.failureMessages.length &&
      Array.isArray(row.ancestorTitles) && text(row.title), "invalid Vitest result");
    if (row.ancestorTitles.length === 1 && row.ancestorTitles[0] === "client scripts") direct.push(row);
  }
  const actual = indexBy(direct, (row) => row.title, "client result");
  requireRule(actual.delete("are found"), "missing client discovery assertion");
  for (const [id, runner] of outside) {
    if (runner === "client") requireRule(actual.delete(id), "missing client result " + id);
  }
  compare(expected, actual, "missing client result", "unknown client result");
  return Array.from(expected.values(), (item) => record(item, "client", "passed"));
}

function* specs(suites) {
  for (const suite of suites) {
    yield* suite.specs;
    if (suite.suites !== undefined) yield* specs(suite.suites);
  }
}

export function browserCases(report, levels, listing) {
  requireRule(Array.isArray(report.errors) && !report.errors.length, "Playwright reported errors");
  const records = [];
  const ids = new Set();
  for (const spec of specs(report.suites)) {
    requireRule(spec.ok === true && text(spec.title) && text(spec.file), "invalid browser spec");
    const tests = indexBy(spec.tests, (t) => t.projectName, "browser project");
    compare(new Set(engines), tests, "missing engine", "unknown engine");
    let first;
    for (const engine of engines) {
      const t = tests.get(engine);
      const values = (name) => t.annotations.filter((a) => a.type === name).map((a) => a.description);
      const one = (name) => {
        const items = values(name);
        requireRule(items.length === 1 && text(items[0]), "expected one " + name + " on " + spec.title);
        return items[0];
      };
      const item = { id: one("case"), binding: one("binding"), codec: one("codec"), levels: values("level").sort() };
      checkAxes(item, levels, item.id);
      requireRule(slug.test(item.id) && item.binding === "ws" && t.projectId === engine &&
        t.expectedStatus === "passed" && Array.isArray(t.results), "invalid browser test " + item.id);
      first ??= json(item);
      requireRule(first === json(item), "browser metadata differs across engines for " + item.id);
      if (listing) {
        requireRule(t.status === "skipped" && !t.results.length, "expected discovery only");
      } else {
        const attempt = t.results[0];
        requireRule(t.status === "expected" && t.results.length === 1 && attempt.status === "passed" &&
          attempt.retry === 0 && !attempt.error && Array.isArray(attempt.errors) && !attempt.errors.length,
        "browser did not pass exactly once " + item.id + "/" + engine);
      }
      records.push(record(item, "browser", listing ? "listed" : "passed", {
        engine, file: spec.file, title: spec.title,
      }));
    }
    const id = records.at(-1).id;
    requireRule(!ids.has(id), "duplicate browser case " + id);
    ids.add(id);
  }
  const stats = report.stats;
  requireRule(records.length && stats.expected === (listing ? 0 : records.length) &&
    stats.skipped === (listing ? records.length : 0) && stats.unexpected === 0 && stats.flaky === 0,
  "inconsistent Playwright totals");
  return records;
}

function sectionIndex(doc, levels) {
  const table = indexBy(rows(doc, "levels"), (row) => row.level, "level");
  compare(new Set(levels), table, "missing level", "unknown level");
  for (const row of table.values()) {
    fields(row, ["level", "sections"]);
    requireRule(Array.isArray(row.sections), "invalid sections");
    indexBy(row.sections, (entry) => entry.section, "section");
    for (const entry of row.sections) {
      fields(entry, ["section", "issue"]);
      requireRule(text(entry.section) && positive(entry.issue), "invalid section owner");
    }
  }
  return table;
}

function passingCells(records, inventory, sections) {
  const cells = [];
  const claims = [];
  for (const implementation of implementations) {
    const runner = implementation === "rust-server" ? "server" : "client";
    const core = new Set();
    for (const level of reportLevels) {
      for (const codec of codecs) {
        const tuple = { implementation, level, binding: "ws", codec };
        const relevant = records.filter((r) => r.codec === codec && r.levels.includes(level));
        const scripts = relevant.filter((r) => r.runner === runner);
        const browsers = runner === "client" ? relevant.filter((r) => r.runner === "browser") : [];
        const applicable = [...scripts, ...browsers];
        const failed = applicable.filter((r) => r.status !== "passed");
        const missing = [];
        if (!scripts.length) missing.push("scripts");
        if (runner === "client" && !browsers.length) missing.push("browser cases");
        if (level !== "Core" && !core.has(codec)) missing.push("Core");
        if (!missing.length && !failed.length) {
          claims.push(tuple);
          if (level === "Core") core.add(codec);
        }
        const cited = new Set(scripts.flatMap(({ id }) => inventory[runner].get(id).spec));
        const refs = sections.get(level).sections;
        cells.push({
          ...tuple, applicable: applicable.length, passed: applicable.length - failed.length,
          failed: failed.length, missing, blockers: failed.map(({ id, issue }) => ({ id, issue })),
          numbered: refs.length, uncovered: refs.filter(({ section }) => !cited.has(section)),
        });
      }
    }
  }
  return { cells, claims: json({ version: 1, cells: claims }) };
}

export function evaluate({ levels, sections, groups, known, server, client, list, browser }) {
  const inventory = expectedCases(groups, levels);
  const discovered = browserCases(list, levels, true);
  const executed = browserCases(browser, levels, false);
  const identity = ({ status, ...metadata }) => JSON.stringify(metadata);
  compare(
    new Set(discovered.map(identity)), new Set(executed.map(identity)),
    "missing browser test", "unknown browser test",
  );
  const records = [
    ...serverResults(server, inventory.server, known),
    ...clientResults(client, inventory),
    ...executed,
  ];
  const outside = [...inventory.outside.keys()];
  return { records, outside, ...passingCells(records, inventory, sectionIndex(sections, levels)) };
}

function claimIndex(source, cells) {
  const parsed = rows(JSON.parse(source), "cells");
  const order = new Map(cells.map((row, i) => [key(row), i]));
  const valid = parsed.map(({ implementation, level, binding, codec }) => {
    const row = { implementation, level, binding, codec };
    requireRule(Object.values(row).every(text) && order.has(key(row)), "unsupported claim " + key(row));
    return row;
  });
  valid.sort((a, b) => order.get(key(a)) - order.get(key(b)));
  requireRule(source === json({ version: 1, cells: valid }), "noncanonical claims");
  return indexBy(valid, key, "claim");
}

export function renderMatrix(result, source) {
  const claims = claimIndex(source, result.cells);
  const output = [
    "### Recorded cases", "",
    "| Implementation | Level | WS/cbor | WS/json |",
    "|---|---|---|---|",
  ];
  for (const implementation of implementations) {
    for (const level of reportLevels) {
      const row = [implementation === "rust-server" ? "Rust server" : "TypeScript client", level];
      for (const codec of codecs) {
        const id = key({ implementation, level, binding: "ws", codec });
        const cell = result.cells.find((item) => key(item) === id);
        const reasons = cell.blockers.map(({ issue }) => issueLink(issue));
        if (cell.missing.length) reasons.push("Needs " + cell.missing.join(", "));
        const outcome = claims.has(id) ? "Pass" : reasons.join(", ");
        const gaps = cell.uncovered.map(({ section, issue }) => "\u00a7" + section + " " + issueLink(issue));
        const coverage = !cell.numbered ? "No direct numbered references" :
          gaps.length ? "Uncovered " + gaps.join(", ") : "All numbered references cited";
        row.push(outcome + "<br>" + coverage);
      }
      output.push("| " + row.join(" | ") + " |");
    }
  }
  return output.join("\n") + "\n\n";
}

function readmeMatrix(source) {
  const headings = [];
  let fence;
  for (const match of source.matchAll(/^.*$/gm)) {
    const line = match[0];
    if (fence) {
      if (fence.test(line)) fence = undefined;
      continue;
    }
    const start = /^ {0,3}(`{3,}|~{3,})/.exec(line)?.[1];
    if (start) {
      fence = new RegExp("^ {0,3}" + start[0] + "{" + start.length + ",}\\s*$");
      continue;
    }
    const heading = /^ {0,3}(#{1,6})[ \t]+(.+?)\s*$/.exec(line);
    if (heading) headings.push({ depth: heading[1].length, title: heading[2], at: match.index });
  }
  const find = (depth, title) => {
    const matches = headings.filter((h) => h.depth === depth && h.title === title);
    requireRule(matches.length === 1, "expected one README heading " + title);
    return headings.indexOf(matches[0]);
  };
  const section = find(2, "Conformance");
  const start = find(3, "Recorded cases");
  requireRule(start > section && headings[start + 1] &&
    headings.slice(section + 1, start).every((h) => h.depth > 2), "invalid README boundaries");
  return source.slice(headings[start].at, headings[start + 1].at);
}

export function checkConformance(result, source, readme) {
  const claims = claimIndex(source, result.cells);
  const passing = claimIndex(result.claims, result.cells);
  compare(claims, passing, "claimed but did not pass", "unclaimed pass");
  requireRule(readmeMatrix(readme) === renderMatrix(result, source), "stale README matrix");
}

function read(file) {
  requireRule(lstatSync(file).isFile(), "expected a regular file " + file);
  return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(readFileSync(file));
}

export function readReport(file) {
  return JSON.parse(read(file));
}

export function sources() {
  const folder = join(root, "vectors/scripts");
  const files = readdirSync(folder).filter((name) => name.endsWith(".json")).sort();
  const groups = Object.fromEntries(files.map((file) => [file, readReport(join(folder, file))]));
  const levels = readReport(join(root, "vectors/schema/scripts.schema.json")).$defs.case.properties.levels.items.enum;
  return { groups, levels };
}

function main(dir) {
  requireRule(
    process.argv.length === 3 && isAbsolute(dir),
    "usage: node scripts/conformance.mjs <absolute run directory>",
  );
  const report = (name) => readReport(join(dir, name + ".json"));
  const result = evaluate({
    ...sources(), sections: readReport(join(root, "conformance/sections.json")),
    known: read(join(root, "conformance/known-failures.json")),
    server: report("server"), client: report("client"), list: report("browser-list"), browser: report("browser"),
  });
  const { records, cells, claims, outside } = result;
  const revision = execFileSync("git", ["rev-parse", "HEAD"], { cwd: root, encoding: "utf8" }).trim();
  const write = (file, data) => writeFileSync(join(dir, file), data, { flag: "wx" });
  write("run.json", json({ revision, records, outside, cells }));
  write("claims.json", claims);
  write("matrix.md", renderMatrix(result, claims));
  for (const row of records) console.log(row.status, row.runner, row.id, row.engine ?? "", row.codec);
  for (const cell of cells) console.log(key(cell), cell.passed + "/" + cell.applicable, ...cell.missing);
  checkConformance(result, read(join(root, "conformance/claims.json")), read(join(root, "README.md")));
}

if (import.meta.main ?? (process.argv[1] === fileURLToPath(import.meta.url))) {
  try {
    main(process.argv[2]);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(message.replace(/[\r\n]+/g, "; "));
    process.exitCode = 1;
  }
}
