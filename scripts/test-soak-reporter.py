import json
import os
from pathlib import Path
import subprocess
import unittest

import yaml


WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/soak.yml"
MOCK_GH = r"""
function gh {
  case "$1 $2" in
    "issue list")
      [[ "$LOOKUP_FAILS" == no ]] || return 1
      shift 2
      local author= query= state=
      while (( $# > 0 )); do
        case "$1" in
          --author) author=$2 ;;
          --state) state=$2 ;;
          --jq) query=$2 ;;
          --limit|--json) ;;
          *) return 2 ;;
        esac
        shift 2
      done
      jq -c --arg author "$author" --arg state "$state" \
        '[.[] | select(.state == $state and ($author == "" or .author == $author))]' \
        <<< "$ISSUES" | jq -r "$query"
      ;;
    "issue create"|"issue comment") printf '%s\n' "$@" ;;
    *) return 2 ;;
  esac
}
"""


class SoakReporterTest(unittest.TestCase):
    def setUp(self):
        workflow = yaml.safe_load(WORKFLOW.read_text())
        self.step, = workflow["jobs"]["report-failure"]["steps"]
        self.title = self.step["env"]["TITLE"]
        self.user_issue = {"number": 7, "state": "open", "author": "contributor", "title": self.title}
        self.bot_issue = dict(self.user_issue, number=9, author="github-actions[bot]")
        self.run_url = "https://example.invalid/fixture/repo/actions/runs/321/attempts/2"

    def report(self, issues, lookup_fails=False):
        env = {
            "PATH": os.environ["PATH"],
            "GITHUB_SERVER_URL": "https://example.invalid",
            "GH_REPO": "fixture/repo",
            "GITHUB_RUN_ID": "321",
            "GITHUB_RUN_ATTEMPT": "2",
            "SOAK_RESULT": "failure",
            "TITLE": self.title,
            "ISSUES": json.dumps(issues),
            "LOOKUP_FAILS": "yes" if lookup_fails else "no",
        }
        return subprocess.run(
            ["bash", "-c", MOCK_GH + self.step["run"]],
            env=env, capture_output=True, text=True,
        )

    def test_comments_on_bot_issue_when_user_issue_has_same_title(self):
        result = self.report([self.user_issue, self.bot_issue])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines()[:3], ["issue", "comment", "9"])
        self.assertIn(self.run_url, result.stdout)

    def test_creates_issue_when_no_open_bot_issue_has_exact_title(self):
        issues = [
            self.user_issue,
            dict(self.bot_issue, title=self.title + " again"),
            dict(self.bot_issue, state="closed"),
        ]
        result = self.report(issues)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines()[:4], ["issue", "create", "--title", self.title])
        self.assertIn(self.run_url, result.stdout)

    def test_lookup_failure_stops_before_writing(self):
        result = self.report([], lookup_fails=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
