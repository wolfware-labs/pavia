module.exports = async function reportSoakFailure({ github, context, result }) {
  if (result !== "failure" && result !== "cancelled") {
    throw new Error(`Unexpected soak result: ${result}`);
  }

  const title = "Nightly soak failed";
  const { owner, repo } = context.repo;
  const { issues } = github.rest;
  const open = await github.paginate(issues.listForRepo, { owner, repo, state: "open", per_page: 100 });
  const matches = open.filter(issue =>
    !("pull_request" in issue) && issue.user?.login === "github-actions[bot]" && issue.title === title
  );
  const runUrl = `${context.serverUrl}/${owner}/${repo}/actions/runs/${context.runId}/attempts/${context.runAttempt}`;
  const body = `The [soak run](${runUrl}) ended with status ${result}.`;
  if (matches.length > 0) {
    const number = matches.reduce((lowest, issue) => Math.min(lowest, issue.number), matches[0].number);
    await issues.createComment({ owner, repo, issue_number: number, body });
    return { action: "comment", number };
  }

  const { data } = await issues.create({ owner, repo, title, body });
  return { action: "create", number: data.number };
};
