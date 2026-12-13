const assert = require('node:assert/strict')
const { beforeEach, mock, test } = require('node:test')

const context = {
  repo: { owner: 'fixture', repo: 'repo' },
  serverUrl: 'https://example.invalid',
  runId: 321,
  runAttempt: 2,
}
const title = 'Nightly soak failed'
const runUrl = 'https://example.invalid/fixture/repo/actions/runs/321/attempts/2'
const botIssue = { number: 9, title, user: { login: 'github-actions[bot]' } }
const userIssue = { number: 7, title, user: { login: 'contributor' } }

let report
beforeEach(() => {
  report = require('./report-soak-failure.cjs')
})

function fixture(list = [], lookupError) {
  const issues = {
    listForRepo() {},
    create: mock.fn(async () => ({ data: { number: 42 } })),
    createComment: mock.fn(async () => ({})),
  }
  const paginate = mock.fn(async (method, params) => {
    assert.equal(method, issues.listForRepo)
    assert.deepEqual(params, { owner: 'fixture', repo: 'repo', state: 'open', per_page: 100 })
    if (lookupError) throw lookupError
    return list
  })
  return { github: { rest: { issues }, paginate }, issues }
}

test('comments on the bot issue when a contributor used the same title', async () => {
  const { github, issues } = fixture([userIssue, botIssue])
  const result = await report({ github, context, result: 'failure' })
  assert.deepEqual(result, { action: 'comment', number: 9 })
  assert.equal(github.paginate.mock.callCount(), 1)
  assert.equal(issues.create.mock.callCount(), 0)
  assert.equal(issues.createComment.mock.callCount(), 1)
  assert.deepEqual(issues.createComment.mock.calls[0].arguments, [{
    owner: 'fixture', repo: 'repo', issue_number: 9,
    body: `The [soak run](${runUrl}) ended with status failure.`,
  }])
})

test('creates an issue when no bot issue has the exact title', async () => {
  const { github, issues } = fixture([
    userIssue,
    { ...botIssue, title: 'Nightly soak failed again' },
    { ...botIssue, title: 'nightly soak failed' },
    { ...botIssue, title: 'Nightly soak failed ' },
    { ...botIssue, pull_request: {} },
    { ...botIssue, user: { login: 'github-actions' } },
    { ...botIssue, user: null },
  ])
  const result = await report({ github, context, result: 'failure' })
  assert.deepEqual(result, { action: 'create', number: 42 })
  assert.equal(issues.createComment.mock.callCount(), 0)
  assert.equal(issues.create.mock.callCount(), 1)
  assert.deepEqual(issues.create.mock.calls[0].arguments, [{
    owner: 'fixture', repo: 'repo', title,
    body: `The [soak run](${runUrl}) ended with status failure.`,
  }])
})

test('comments on the lowest numbered matching issue', async () => {
  const { github, issues } = fixture([{ ...botIssue, number: 15 }, { ...botIssue, number: 11 }])
  assert.deepEqual(await report({ github, context, result: 'failure' }), { action: 'comment', number: 11 })
  assert.equal(issues.createComment.mock.calls[0].arguments[0].issue_number, 11)
})

test('includes the cancelled status in the issue body', async () => {
  const { github, issues } = fixture()
  await report({ github, context, result: 'cancelled' })
  assert.match(issues.create.mock.calls[0].arguments[0].body, /status cancelled\.$/)
})

test('propagates a listing failure before attempting a write', async () => {
  const error = new Error('listing failed')
  const { github, issues } = fixture([], error)
  await assert.rejects(report({ github, context, result: 'failure' }), error)
  assert.equal(issues.create.mock.callCount(), 0)
  assert.equal(issues.createComment.mock.callCount(), 0)
})

test('rejects unsupported results before any request', async () => {
  const { github, issues } = fixture()
  for (const result of ['success', 'skipped', '', undefined]) {
    await assert.rejects(report({ github, context, result }))
  }
  assert.equal(github.paginate.mock.callCount(), 0)
  assert.equal(issues.create.mock.callCount(), 0)
  assert.equal(issues.createComment.mock.callCount(), 0)
})
