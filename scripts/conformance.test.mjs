import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import * as checker from "./conformance.mjs";

const root = join(import.meta.dirname, "..");
const read = (path) => readFileSync(join(root, path), "utf8");
const schema = JSON.parse(read("vectors/schema/scripts.schema.json"));
const levels = schema.$defs.case.properties.levels.items.enum;
const json = (value) => JSON.stringify(value, null, 2) + "\n";
const engines = ["chromium", "firefox", "webkit"];
const cbor = { binding: "ws", codec: "cbor" };
const core = { ...cbor, levels: ["Core"] };
const multi = { ...cbor, levels: ["Streaming", "Server calls"] };
const terminal = [{ expect_close: { code: "NORMAL", within_ms: 100 } }];
const clientId = (id) => "scripts/client.json#" + id;
const serverId = (id) => "scripts/server.json#" + id;

function specLevels(text) {
  const block = /^### 17\.1 .+\n([\s\S]+?)^### 17\.2 /m.exec(text)?.[1];
  assert.ok(block, "missing 17.1");
  const [header, divider, ...rows] = block.trim().split("\n").filter((line) => line.startsWith("|"));
  assert.equal(header, "| Level | Includes |");
  assert.equal(divider, "|---|---|");
  return rows.map((row) => {
    const [, level, includes] = row.match(/^\| \*\*([^*]+)\*\* \| ([^|]+) \|$/u) ?? [];
    assert.ok(level, row);
    const sections = [];
    const rest = includes.replace(/\u00a7(\d+)(?:\.(\d+))?(?:-(\d+)\.(\d+))?/gu, (_, major, start, endMajor, end) => {
      if (!end) sections.push(start ? major + "." + start : major);
      else {
        assert.equal(major, endMajor);
        assert.ok(Number(start) <= Number(end));
        for (let i = Number(start); i <= Number(end); i++) sections.push(major + "." + i);
      }
      return "@";
    });
    assert.doesNotMatch(rest, /\u00a7|@[-–.\d]/u);
    assert.equal(new Set(sections).size, sections.length);
    return { level, sections };
  });
}

function compareSpec(spec, names, table) {
  const fromSpec = specLevels(spec);
  const expected = fromSpec.map((row) => row.level);
  assert.equal(new Set(expected).size, expected.length);
  assert.deepEqual(names.toSorted(), expected.toSorted());
  assert.deepEqual(table.levels.map((row) => row.level), expected);
  for (const [i, { sections }] of table.levels.entries()) {
    assert.deepEqual(sections.map((item) => item.section), fromSpec[i].sections);
    for (const { issue } of sections) assert.ok(Number.isSafeInteger(issue) && issue > 0);
  }
}

test("level enum and section owners match the protocol table both ways", () => {
  const spec = read("spec/pavia-protocol.md");
  const file = "conformance/sections.json";
  const table = JSON.parse(read(file));
  compareSpec(spec, levels, table);
  assert.throws(() => compareSpec(spec, levels.slice(1), table));
  assert.throws(() => compareSpec(spec, [...levels, "Extra"], table));
  for (const change of [
    (rows) => rows.pop(),
    (rows) => rows.push(rows[0]),
    (rows) => rows[0].sections.shift(),
    (rows) => rows[0].sections.push({ section: "7.11", issue: 1 }),
    (rows) => delete rows[0].sections[0].issue,
  ]) {
    const copy = structuredClone(table);
    change(copy.levels);
    assert.throws(() => compareSpec(spec, levels, copy));
  }
  assert.throws(() => compareSpec(spec.replace("\u00a77.1-7.4", "\u00a77.1-8.4"), levels, table));
});

function clientReport(ids) {
  const assertions = ["are found", ...ids].map((title) => ({
    title, ancestorTitles: ["client scripts"], status: "passed", failureMessages: [],
  }));
  assertions.push({ ...assertions[1], ancestorTitles: ["calls in client scripts"] });
  return {
    success: true, numTotalTests: assertions.length, numPassedTests: assertions.length,
    numFailedTests: 0, numPendingTests: 0, numTodoTests: 0,
    testResults: [{
      name: join(root, "clients/typescript/packages/client/test/conformance.test.ts"),
      status: "passed", assertionResults: assertions,
    }],
  };
}

function browserReport(list) {
  const specs = [core, multi].map(({ levels }, index) => ({
    title: "case " + index, file: "test.e2e.ts", ok: true,
    tests: engines.map((projectName) => ({
      projectName, projectId: projectName, expectedStatus: "passed",
      annotations: [
        { type: "case", description: "case-" + index }, { type: "binding", description: "ws" },
        { type: "codec", description: "cbor" }, ...levels.map((description) => ({ type: "level", description })),
      ],
      status: list ? "skipped" : "expected",
      results: list ? [] : [{ status: "passed", retry: 0, errors: [] }],
    })),
  }));
  return {
    suites: [{ specs: [], suites: [{ specs }] }], errors: [],
    stats: { expected: list ? 0 : 6, skipped: list ? 6 : 0, unexpected: 0, flaky: 0 },
  };
}

function fixture() {
  const groups = {
    "server.json": { group: "server", cases: [
      { ...core, binding: "any", id: "ping", spec: ["7.1"], steps: terminal },
      { ...multi, id: "reverse", spec: ["8.8"], steps: terminal },
    ] },
    "client.json": { group: "client", runner: "client", cases: [
      { ...core, id: "close", spec: ["7.10"], steps: terminal },
      { ...multi, id: "stream", spec: ["8.8"], steps: terminal },
      { ...core, codec: "json", id: "json", spec: ["7.6"], steps: terminal },
    ] },
  };
  const sections = { version: 1, levels: levels.map((level, i) => ({
    level, sections: [
      [{ section: "7.1", issue: 27 }, { section: "7.6", issue: 114 }, { section: "7.10", issue: 29 }],
      [], [{ section: "8.8", issue: 57 }],
    ][i] ?? [],
  })) };
  return structuredClone({
    levels, sections, groups, known: json({ version: 1, failures: [] }),
    server: { version: 1, cases: ["ping", "reverse"].map((id) => ({ id: serverId(id), ...cbor, status: "passed" })) },
    client: clientReport(["close", "stream", "json"].map(clientId)),
    list: browserReport(true), browser: browserReport(false),
  });
}

function failed() {
  const data = fixture();
  const failure = { id: serverId("ping"), step: 1, verb: "expect_close", cause: "still open after 100 ms", issue: 43 };
  data.known = json({ version: 1, failures: [failure] });
  Object.assign(data.server.cases[0], {
    status: "failed", step: failure.step, verb: failure.verb, message: failure.cause,
  });
  return data;
}

const { evaluate } = checker;
const page = (matrix) => "# Project\n\n## Conformance\n\nLegend\n\n" + matrix + "## Install\n";
const matrix = (result) => checker.renderMatrix(result, result.claims);

test("one complete run, exact axes, overlapping tags and no double counting", () => {
  const result = evaluate(fixture());
  assert.equal(result.records.length, 11);
  assert.equal(result.cells.length, 12);
  const { cells } = JSON.parse(result.claims);
  assert.equal(cells.length, 6);
  assert.ok(cells.every((cell) => cell.codec === "cbor" && cell.binding === "ws"));
  assert.equal(cells.filter((cell) => cell.implementation === "rust-server").length, 3);
  const md = matrix(result);
  assert.match(md, /7\.6.*#114/);
  assert.match(md, /No direct numbered references/);
  assert.doesNotThrow(() => checker.checkConformance(result, result.claims, page(md)));
  const client = result.cells.find(
    (row) => row.implementation === "typescript-client" && row.level === "Core" && row.codec === "cbor",
  );
  assert.deepEqual(client.uncovered.map((s) => s.section), ["7.1", "7.6"]);
  assert.equal(client.applicable, 4);
  assert.equal(client.passed, 4);
});

test("claim comparison rejects both differences, including failed and empty cells", () => {
  const result = evaluate(fixture());
  const bad = evaluate(failed());
  assert.equal(JSON.parse(bad.claims).cells.length, 3);
  assert.match(matrix(bad), /#43/);
  assert.doesNotMatch(matrix(bad), /still open/);
  assert.doesNotThrow(() => checker.checkConformance(bad, bad.claims, page(matrix(bad))));
  assert.throws(() => checker.checkConformance(bad, result.claims, page(matrix(result))), /claimed.*rust-server.*Core/);
  assert.throws(() => checker.checkConformance(result, bad.claims, page(matrix(bad))), /unclaimed.*rust-server/);
  const wrong = JSON.parse(result.claims);
  wrong.cells[0].codec = "json";
  assert.throws(
    () => checker.checkConformance(result, json(wrong), page(matrix(result))),
    /claimed.*json[\s\S]*unclaimed.*cbor/,
  );
  const changed = failed();
  changed.known = changed.known.replace("43", "88");
  assert.equal(matrix(evaluate(changed)), matrix(bad).replaceAll("43", "88"));
  const empty = fixture();
  empty.groups["server.json"].cases.pop();
  empty.server.cases.pop();
  const sparse = evaluate(empty);
  assert.throws(() => checker.checkConformance(sparse, result.claims, page(matrix(result))), /claimed.*Streaming/);
  assert.ok(sparse.cells.some((row) => row.applicable === 0 && row.uncovered.some((s) => s.section === "8.8")));
});

test("reconcile the full failure set before showing reasons", () => {
  for (const mutate of [
    (f) => f.pop(), (f) => f.push(f[0]), (f) => f[0].id = serverId("reverse"),
    (f) => f[0].step++, (f) => f[0].verb = "send", (f) => f[0].cause += "!",
    (f) => f[0].issue = 0, (f) => f[0].issue = true, (f) => f[0].other = 0,
  ]) {
    const input = failed();
    const known = JSON.parse(input.known);
    mutate(known.failures);
    input.known = json(known);
    assert.throws(() => evaluate(input));
  }
  for (const known of [undefined, "{", failed().known.trim(), failed().known.replace('"version": 1', '"version": 2')]) {
    assert.throws(() => evaluate({ ...failed(), known }));
  }
  assert.throws(() => evaluate({ ...failed(), server: fixture().server }));
});

test("failure details must match the pinned step and verb", () => {
  const data = failed();
  data.groups["server.json"].cases[0].steps = [...terminal, ...terminal];
  evaluate(data);
  const row = data.server.cases[0];
  row.step = 2;
  assert.throws(() => evaluate(data), /changed failure/, "another valid step");
  row.step = 1;
  row.verb = "send";
  assert.throws(() => evaluate(data), /changed failure/, "another verb");
});

test("known failures must have ascending ids", () => {
  const data = failed();
  const second = serverId("reverse");
  data.server.cases[1] = { ...data.server.cases[0], id: second };
  const pins = JSON.parse(data.known);
  pins.failures.push({ ...pins.failures[0], id: second });
  evaluate({ ...data, known: json(pins) });
  pins.failures.reverse();
  assert.throws(() => evaluate({ ...data, known: json(pins) }), /invalid known failure/);
});

test("the recorded subsection belongs to Conformance", () => {
  const result = evaluate(fixture());
  const readme = page(matrix(result)).replace("Legend", "## Other");
  assert.throws(() => checker.checkConformance(result, result.claims, readme), /invalid README boundaries/);
});

test("client discovery is required even when every case passes", () => {
  const data = fixture();
  data.client.testResults[0].assertionResults.shift();
  data.client.numTotalTests--;
  data.client.numPassedTests--;
  assert.throws(() => evaluate(data), /missing client discovery assertion/);
});

test("reject malformed, stale, missing or duplicate script records", () => {
  for (const mutate of [
    (d) => d.groups["client.json"].cases[0].id = "ping",
    (d) => d.groups["server.json"].runner = null,
    (d) => d.groups["server.json"].cases[0].levels = ["core"],
    (d) => d.groups["server.json"].cases[0].levels = ["Core", "Core"],
    (d) => d.groups["server.json"].cases[0].codec = "other",
    (d) => d.groups["server.json"].cases[0].binding = null,
    (d) => d.sections.levels[0].sections[0].issue = false,
    (d) => d.server.cases[0].codec = "json",
    (d) => d.server.cases[0].status = "skipped",
    (d) => d.server.cases[0].extra = 0,
    (d) => d.server.cases.pop(),
    (d) => d.server.cases[1].id = serverId("ping"),
    (d) => d.server.cases[0].id = clientId("close"),
    (d) => d.client.success = false,
    (d) => d.client.testResults[0].name += ".bak",
    (d) => d.client.testResults[0].assertionResults[1].title = "are found",
    (d) => d.client.testResults[0].assertionResults[1].status = "pending",
    (d) => d.client.numTotalTests = true,
    (d) => d.client.testResults[0].assertionResults[2].title = clientId("close"),
  ]) {
    const data = fixture();
    mutate(data);
    assert.throws(() => evaluate(data), String(mutate));
  }
});

test("outside the report scope does not mean passed", () => {
  const data = fixture();
  data.groups["server.json"].runner = "server";
  const cases = data.groups["server.json"].cases;
  cases.push({ ...cases[0], binding: "wt", id: "future" }, { ...cases[0], levels: ["Resumption"], id: "resume" });
  cases[1].levels = ["Server calls", "Streaming", "Resumption"];
  const clients = data.groups["client.json"].cases;
  clients.push(
    { ...clients[0], levels: ["Resumption"], id: "client-resume" },
    { ...clients[0], binding: "wt", id: "client-future" },
  );
  const ids = clients.map(({ id }) => clientId(id));
  data.client = clientReport(ids);
  const result = evaluate(data);
  assert.deepEqual(result.outside, [
    serverId("future"), serverId("resume"), clientId("client-resume"), clientId("client-future"),
  ]);
  const baseline = evaluate(fixture());
  assert.equal(result.claims, baseline.claims);
  assert.deepEqual(result.cells, baseline.cells);
  assert.ok(result.records.every(({ id }) => !result.outside.includes(id)));
  for (const id of [clientId("client-resume"), clientId("client-future")]) {
    const missing = clientReport(ids.filter((title) => title !== id));
    assert.throws(() => evaluate({ ...data, client: missing }), /missing client result/);
    const failed = clientReport(ids);
    failed.testResults[0].assertionResults.find((row) => row.title === id).status = "failed";
    assert.throws(() => evaluate({ ...data, client: failed }), /invalid Vitest result/);
  }
  const wrongRunner = clientReport([...ids, serverId("future")]);
  assert.throws(() => evaluate({ ...data, client: wrongRunner }), /unknown client result/);
});

test("browser discovery, identity and attempts must agree on every engine", () => {
  for (const mutate of [
    (t) => t.pop(), (t) => t[1].projectName = "chromium", (t) => t[0].status = "flaky",
    (t) => t[0].expectedStatus = "failed", (t) => t[0].results.push(t[0].results[0]),
    (t) => t[0].results[0].retry++, (t) => t[0].results[0].errors.push({}),
    (t) => t[1].annotations.pop(), (t) => t[1].annotations[2].description = "json",
    (t) => t.forEach((row) => row.annotations[0].description = "other"),
    (t) => t[1].annotations.push(t[1].annotations[0]),
  ]) {
    const data = fixture();
    mutate(data.browser.suites[0].suites[0].specs[0].tests);
    assert.throws(() => evaluate(data), String(mutate));
  }
  for (const mutate of [
    (d) => d.browser = d.list, (d) => d.browser.stats.expected--, (d) => d.browser.errors.push({}),
    (d) => d.browser.suites[0].suites[0].specs.pop(),
    (d) => d.list.suites[0].suites[0].specs[0].title += "!",
    (d) => d.list.suites[0].suites[0].specs[0].tests.pop(),
  ]) {
    const data = fixture();
    mutate(data);
    assert.throws(() => evaluate(data), String(mutate));
  }
});

test("only canonical claims and the exact generated subsection match", () => {
  const result = evaluate(fixture());
  const { claims } = result;
  const md = matrix(result);
  assert.match(md, /^### Recorded cases/);
  const good = page(md);
  for (const bad of [
    claims.trim(), claims.replace('"version": 1', '"version": 1, "version": 1'),
    claims.replace('"version": 1', '"version": 2'), claims.replace("Core", "__proto__"),
    claims.replace("binding", "extra"), claims.replace("ws", "wt"),
    json({ version: 1, cells: JSON.parse(claims).cells.reverse() }),
    json({ version: 1, cells: [...JSON.parse(claims).cells, JSON.parse(claims).cells[0]] }),
  ]) assert.throws(() => checker.checkConformance(result, bad, good));
  for (const bad of [
    good + good, page(md + md), page(""), good.replace("Pass", ""), good.replace("#114", "#1"),
    good.replace("## Install", ""), good.replace("## Conformance", "## Other"),
  ]) assert.throws(() => checker.checkConformance(result, claims, bad));
  checker.checkConformance(
    result, claims,
    good.replace("Legend", "```\n### Recorded cases\n```\nNew prose") + "After\n",
  );
});

function scratch(t) {
  const dir = mkdtempSync(join(tmpdir(), "conformance test "));
  t.after(() => rmSync(dir, { force: true, recursive: true }));
  return dir;
}

test("conformance CLI reports a missing directory in one line", (t) => {
  const dir = join(scratch(t), "missing");
  const cli = join(root, "scripts/conformance.mjs");
  const run = spawnSync(process.execPath, [cli, dir], { encoding: "utf8" });
  assert.equal(run.status, 1);
  assert.match(run.stderr, /^[^\n]*ENOENT[^\n]*server\.json[^\n]*\n$/);
});

test("conformance CLI checks arguments without import.meta.main", (t) => {
  const cli = join(scratch(t), "conformance.mjs");
  writeFileSync(cli, "delete import.meta.main;\n" + read("scripts/conformance.mjs"));
  const run = spawnSync(process.execPath, [cli, "relative"], { encoding: "utf8" });
  assert.equal(run.status, 1);
  assert.match(run.stderr, /^usage: node scripts\/conformance\.mjs /);
});

test("server records every applicable script over a real socket", (t) => {
  const path = join(scratch(t), "server.json");
  const target = ["conformance", "record_scripts"];
  const result = spawnSync("cargo", ["test", "--locked", "-p", "pavia-server", "--test", ...target, "--", "--exact"], {
    cwd: root, encoding: "utf8", env: { ...process.env, PAVIA_CONFORMANCE_SERVER: path },
  });
  assert.equal(result.status, 0, result.stderr + result.stdout);
  assert.match(result.stdout, /1 passed; 0 failed/);
  const { cases } = checker.readReport(path);
  const { groups, levels } = checker.sources();
  const { server } = checker.expectedCases(groups, levels);
  assert.deepEqual(cases.map((r) => r.id).sort(), [...server.keys()].sort());
  for (const row of cases) {
    assert.equal(row.codec, server.get(row.id).codec);
    assert.equal(row.binding, "ws");
    assert.ok(["passed", "failed"].includes(row.status));
  }
});

function requireServerCases(level, outcomes) {
  const { groups, levels } = checker.sources();
  const { server } = checker.expectedCases(groups, levels);
  for (const [name, terminal] of Object.entries(outcomes)) {
    const id = serverId("server-" + name);
    const item = server.get(id);
    assert.ok(item?.levels.includes(level), id);
    assert.equal(item.codec, "cbor");
    const replies = item.steps.filter((s) => s.expect || s.expect_close);
    const last = replies.at(-1);
    assert.equal(last?.expect?.name ?? last?.expect_close?.code, terminal, id);
  }
}

test("server Core cases", () => {
  requireServerCases("Core", { unary: "RESULT", notification: "RESULT", close: "NORMAL" });
});

test("server Streaming cases", () => {
  requireServerCases("Streaming", { pair: "END", upload: "RESULT", echo: "END", cancel: "RESULT", deadline: "ERROR" });
});

test("server reverse cases", () => {
  requireServerCases("Server calls", { confirm: "RESULT", "confirm-error": "ERROR" });
});

const ts = join(root, "clients/typescript");

function pnpm(cwd, args, env = {}) {
  const run = spawnSync("corepack", ["pnpm", "exec", ...args], {
    cwd, encoding: "utf8", env: { ...process.env, ...env },
  });
  assert.equal(run.status, 0, run.stderr + run.stdout);
}

test("client records count the direct suite once despite additional API assertions", (t) => {
  const output = join(scratch(t), "client.json");
  pnpm(ts, ["vitest", "run", "packages/client/test/conformance.test.ts", "--reporter=json", "--outputFile=" + output]);
  const report = checker.readReport(output);
  const { groups, levels } = checker.sources();
  const inventory = checker.expectedCases(groups, levels);
  const records = checker.clientResults(report, inventory);
  assert.equal(records.length, inventory.client.size);
  assert.ok(report.numPassedTests > records.length + 1);
  assert.equal(records.filter((row) => row.id === clientId("client-call-json")).length, 1);
});

test("browser inventory labels every project and covers all three levels", (t) => {
  const output = join(scratch(t), "browser-list.json");
  pnpm(join(ts, "packages/e2e"), ["playwright", "test", "--list", "--reporter=json"], {
    PLAYWRIGHT_JSON_OUTPUT_FILE: output,
  });
  const report = checker.readReport(output);
  const records = checker.browserCases(report, levels, true);
  for (const engine of engines) {
    const cases = records.filter((row) => row.engine === engine);
    assert.equal(cases.length, 7);
    assert.deepEqual(cases.find((row) => row.id === "session")?.levels, ["Core"]);
    assert.deepEqual(cases.find((row) => row.id === "ask")?.levels, ["Core", "Server calls"]);
    assert.equal(cases.filter((row) => row.levels.includes("Streaming")).length, 5);
  }
});

test("CI wiring runs the complete check in ts-e2e and validates script levels in vectors", () => {
  const ci = read(".github/workflows/ci.yml");
  const job = (name) => ci.split("\n  " + name + ":\n")[1].split(/\n  [a-z][\w-]*:\n/)[0];
  for (const name of ["rust", "typescript", "vectors", "ts-integration", "ts-e2e"]) {
    assert.match(job(name), /contents: read/);
  }
  const e2e = job("ts-e2e");
  assert.match(e2e, /shared-key: ts-e2e\n/);
  assert.match(job("ts-integration"), /shared-key: ts-peer\n/);
  assert.match(job("vectors"), /bash scripts\/test-script-levels.sh --ci/);
  assert.match(e2e, /node --test scripts\/conformance.test.mjs/);
  assert.match(e2e, /bash scripts\/check-conformance.sh "\$EVIDENCE"/);
  assert.match(
    e2e,
    /stats.expected !== 21 \|\| stats.unexpected !== 0 \|\| stats.flaky !== 0 \|\| stats.skipped !== 0/,
  );
  assert.match(e2e, /if: failure\(\)[\s\S]+test-results\//);
});

test("fresh run help goes to stderr without starting a runner", (t) => {
  const cwd = scratch(t);
  for (const name of ["check-conformance", "test-script-levels"]) {
    for (const flag of ["-h", "--help"]) {
      const help = spawnSync("bash", [join(root, "scripts", name + ".sh"), flag], { cwd, encoding: "utf8" });
      assert.equal(help.status, 0, help.stderr);
      assert.equal(help.stdout, "");
      assert.ok(help.stderr.startsWith("usage: scripts/" + name + ".sh "));
    }
  }
});

test("fresh run of the script level checks locates the repository from another directory", (t) => {
  const cwd = scratch(t);
  const script = join(root, "scripts/test-script-levels.sh");
  writeFileSync(join(cwd, "uvx"), "#!/usr/bin/env bash\npwd\nexit 42\n", { mode: 0o755 });
  const run = spawnSync("bash", [script], {
    cwd, encoding: "utf8", env: { ...process.env, PATH: cwd + ":" + process.env.PATH },
  });
  assert.equal(run.status, 42);
  assert.equal(run.stdout.trim(), root);
  assert.match(run.stderr, /^test-script-levels: /);
});

test("fresh run isolates each runner and stops on missing output or a failed command", (t) => {
  const work = scratch(t);
  const log = join(work, "log");
  const script = join(root, "scripts/check-conformance.sh");
  const stub = `#!/usr/bin/env bash
set -euo pipefail
case "\${0##*/}:$*" in
  "cargo:test --locked -p pavia-server --test conformance record_scripts -- --exact")
    out=$PAVIA_CONFORMANCE_SERVER ;;
  "corepack:pnpm exec vitest run packages/client/test/conformance.test.ts --reporter=json --outputFile="*)
    out=\${!#}
    out=\${out#--outputFile=} ;;
  "corepack:pnpm exec playwright test --list --reporter=json"|"corepack:pnpm run e2e --reporter=list,json")
    out=$PLAYWRIGHT_JSON_OUTPUT_FILE ;;
  "node:scripts/conformance.mjs "*)
    echo check >> "$LOG"
    exit 0 ;;
  *) exit 77 ;;
esac
name=\${out##*/}
echo "$name" >> "$LOG"
if [[ $name != "$OMIT" ]]; then echo '{}' > "$out"; fi
if [[ $name == "$FAIL" ]]; then exit 8; fi
`;
  for (const cmd of ["cargo", "corepack", "node"]) writeFileSync(join(work, cmd), stub, { mode: 0o755 });
  const run = (args, env = {}) => {
    writeFileSync(log, "");
    const result = spawnSync("bash", [script, ...args], {
      cwd: root, encoding: "utf8",
      env: { ...process.env, PATH: work + ":" + process.env.PATH, LOG: log, OMIT: "", FAIL: "", ...env },
    });
    return { ...result, log: readFileSync(log, "utf8") };
  };
  const path = join(work, "first run");
  const first = run([path]);
  assert.equal(first.status, 0, first.stderr);
  assert.equal(first.log, "server.json\nclient.json\nbrowser-list.json\nbrowser.json\ncheck\n");
  for (const file of ["server", "client", "browser-list", "browser"]) {
    assert.deepEqual(checker.readReport(join(path, file + ".json")), {});
  }
  const link = join(work, "link");
  symlinkSync(join(work, "missing"), link);
  for (const args of [[], [""], ["relative"], [path], [link], [path + "/child", "extra"], [link + "/child"]]) {
    const bad = run(args);
    assert.notEqual(bad.status, 0);
    assert.equal(bad.log, "");
  }
  for (const failure of ["OMIT", "FAIL"]) {
    for (const file of ["server", "client", "browser-list", "browser"]) {
      const bad = run([join(work, failure + file)], { [failure]: file + ".json" });
      assert.notEqual(bad.status, 0);
      assert.ok(bad.log.endsWith(file + ".json\n"));
      if (failure === "OMIT") {
        assert.equal(bad.status, 1);
        assert.match(bad.stderr, /^check-conformance: missing or invalid report:/);
      }
    }
  }
});

test("README section agrees with the committed claims and rejects missing inputs", () => {
  const result = evaluate(fixture());
  assert.throws(() => checker.checkConformance(result, undefined, page(matrix(result))));
  assert.throws(() => checker.checkConformance(result, result.claims, "## Conformance\n\nProse\n\n## Layout\n"));
  const readme = read("README.md");
  assert.match(readme, /^### Recorded cases$/m);
  assert.match(readme, /conformance\/known-failures\.json/);
  const claims = JSON.parse(read("conformance/claims.json"));
  assert.equal(
    (readme.split("### Recorded cases\n")[1].split("\n#")[0].match(/\| Pass<br>/g) ?? []).length,
    claims.cells.length,
  );
});
