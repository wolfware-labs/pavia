---
applyTo: ".github/workflows/**,.github/dependabot.yml,.github/zizmor.yml,zizmor.yml,.gitignore,scripts/**"
---

Reviewing CI and scripts:

- Third-party actions are pinned to a full commit SHA with the version in a comment.
- `permissions` is the minimum the job needs, declared per job; the workflow default is empty or read-only.
- No job that checks out pull request code has write permissions or secrets beyond what it needs; workflows triggered by `pull_request_target` or `issue_comment` never execute code from the pull request.
- Expressions reach a `run:` script through `env:` and are read as quoted shell variables; a `run:` script never contains `${{ }}`.
- Every `actions/checkout` step sets `persist-credentials: false`, unless a named later step in the job needs the token for git.
- Tools installed in CI are pinned to a version.
- The `workflow-audit` job runs zizmor over the repository (the workflows and `.github/dependabot.yml`) with `--collect=all`, so a `.gitignore` line cannot hide a tracked workflow from it; a finding is fixed, or ignored in `.github/zizmor.yml` with its reason. It catches attacker-controllable expressions in a `run:` script, such as `github.head_ref`, but not the others, such as `github.sha` or `runner.temp`: the `env:` rule above covers those.
- The jobs `rust`, `typescript`, `vectors`, `benchmarks`, `exit-criterion`, `ts-integration`, `ts-e2e` and `workflow-audit` keep their job names, since the branch ruleset requires them by name.
- Concurrency groups do not let a job's own side effects (comments, pushes) cancel the run that produced them.
- Scripts run with `set -euo pipefail` (or the equivalent) and fail loudly.
