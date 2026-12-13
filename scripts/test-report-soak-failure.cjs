const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const { mock, test } = require("node:test");
const report = require("./report-soak-failure.cjs");

const context = {
  repo: { owner: "fixture", repo: "repo" },
  serverUrl: "https://example.invalid",
  runId: 321,
  runAttempt: 2,
};
const title = "Nightly soak failed";
const runUrl = "https://example.invalid/fixture/repo/actions/runs/321/attempts/2";
const botIssue = { number: 9, title, user: { login: "github-actions[bot]" } };
const userIssue = { number: 7, title, user: { login: "contributor" } };

function fixture(list = [], lookupError) {
  const issues = {
    listForRepo() {},
    create: mock.fn(async () => ({ data: { number: 42 } })),
    createComment: mock.fn(async () => ({})),
  };
  const paginate = mock.fn(async (method, params) => {
    assert.equal(method, issues.listForRepo);
    assert.deepEqual(params, { owner: "fixture", repo: "repo", state: "open", per_page: 100 });
    if (lookupError) throw lookupError;
    return list;
  });
  return { github: { rest: { issues }, paginate }, issues };
}

test("comments on the bot issue when a contributor used the same title", async () => {
  const { github, issues } = fixture([userIssue, botIssue]);
  const result = await report({ github, context, result: "failure" });
  assert.deepEqual(result, { action: "comment", number: 9 });
  assert.equal(github.paginate.mock.callCount(), 1);
  assert.equal(issues.create.mock.callCount(), 0);
  assert.equal(issues.createComment.mock.callCount(), 1);
  assert.deepEqual(issues.createComment.mock.calls[0].arguments, [{
    owner: "fixture", repo: "repo", issue_number: 9,
    body: `The [soak run](${runUrl}) ended with status failure.`,
  }]);
});

test("creates an issue when no bot issue has the exact title", async () => {
  const { github, issues } = fixture([
    userIssue,
    { ...botIssue, title: "Nightly soak failed again" },
    { ...botIssue, title: "nightly soak failed" },
    { ...botIssue, title: "Nightly soak failed " },
    { ...botIssue, pull_request: {} },
    { ...botIssue, user: { login: "github-actions" } },
    { ...botIssue, user: null },
  ]);
  const result = await report({ github, context, result: "failure" });
  assert.deepEqual(result, { action: "create", number: 42 });
  assert.equal(issues.createComment.mock.callCount(), 0);
  assert.equal(issues.create.mock.callCount(), 1);
  assert.deepEqual(issues.create.mock.calls[0].arguments, [{
    owner: "fixture", repo: "repo", title,
    body: `The [soak run](${runUrl}) ended with status failure.`,
  }]);
});

test("comments on the lowest numbered matching issue", async () => {
  const { github, issues } = fixture([{ ...botIssue, number: 15 }, { ...botIssue, number: 11 }]);
  assert.deepEqual(await report({ github, context, result: "failure" }), { action: "comment", number: 11 });
  assert.equal(issues.createComment.mock.calls[0].arguments[0].issue_number, 11);
});

test("includes the cancelled status in the issue body", async () => {
  const { github, issues } = fixture();
  await report({ github, context, result: "cancelled" });
  assert.match(issues.create.mock.calls[0].arguments[0].body, /status cancelled\.$/);
});

test("propagates a listing failure before attempting a write", async () => {
  const error = new Error("listing failed");
  const { github, issues } = fixture([], error);
  await assert.rejects(report({ github, context, result: "failure" }), error);
  assert.equal(issues.create.mock.callCount(), 0);
  assert.equal(issues.createComment.mock.callCount(), 0);
});

test("rejects unsupported results before any request", async () => {
  const { github, issues } = fixture();
  for (const result of ["success", "skipped", "", undefined]) {
    await assert.rejects(report({ github, context, result }));
  }
  assert.equal(github.paginate.mock.callCount(), 0);
  assert.equal(issues.create.mock.callCount(), 0);
  assert.equal(issues.createComment.mock.callCount(), 0);
});

test("the report-failure workflow runs the reporter with the soak result", async (t) => {
  const root = path.resolve(__dirname, "..");
  const lines = readFileSync(path.join(root, ".github/workflows/soak.yml"), "utf8").split(/\r?\n/);
  const jobStart = lines.findIndex(line => /^  report-failure:\s*$/.test(line));
  assert.notEqual(jobStart, -1, "missing report-failure job");
  const rest = lines.slice(jobStart + 1);
  const nextJob = rest.findIndex(line => /^  \S/.test(line));
  const job = nextJob === -1 ? rest : rest.slice(0, nextJob);

  const script = job.findIndex(line => /^\s+script: \|\s*$/.test(line));
  assert.notEqual(script, -1, "missing script: | block in report-failure");
  const indent = line => line.length - line.trimStart().length;
  const block = [];
  for (const line of job.slice(script + 1)) {
    if (line.trim() && indent(line) <= indent(job[script])) break;
    block.push(line);
  }
  const common = Math.min(...block.filter(line => line.trim()).map(indent));
  const body = block.map(line => line.slice(common)).join("\n");
  assert.ok(body.trim(), "empty script: | block in report-failure");
  assert.ok(job.some(line => line.trim() === "SOAK_RESULT: ${{ needs.soak.result }}"), "missing SOAK_RESULT binding");
  assert.doesNotMatch(job.join("\n"), /gh issue/);
  const checkout = job.findIndex(line => line.includes("uses: actions/checkout@"));
  const githubScript = job.findIndex(line => line.includes("uses: actions/github-script@"));
  assert.notEqual(checkout, -1, "missing uses: actions/checkout@");
  assert.notEqual(githubScript, -1, "missing uses: actions/github-script@");
  assert.ok(checkout < githubScript, "checkout must precede github-script");

  const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
  const run = new AsyncFunction("require", "github", "context", body);
  const workflowRequire = name => require(name.startsWith(".") ? path.resolve(root, name) : name);
  const log = t.mock.method(console, "log", () => {});
  const previous = process.env.SOAK_RESULT;
  try {
    for (const result of ["failure", "cancelled"]) {
      const { github, issues } = fixture();
      process.env.SOAK_RESULT = result;
      await run(workflowRequire, github, context);
      assert.equal(github.paginate.mock.callCount(), 1);
      assert.equal(issues.create.mock.callCount(), 1);
      assert.equal(issues.create.mock.calls[0].arguments[0].body, `The [soak run](${runUrl}) ended with status ${result}.`);
      assert.deepEqual(log.mock.calls.map(call => call.arguments), [[{ action: "create", number: 42 }]]);
      log.mock.resetCalls();
    }
  } finally {
    if (previous === undefined) delete process.env.SOAK_RESULT;
    else process.env.SOAK_RESULT = previous;
  }
});
